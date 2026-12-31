//! `agent:send-message`, `agent:acknowledge-failed-turn` and `agent:interrupt` (`src/main/ipc/agent-handlers.ts`),
//! over `AgentService.sendMessage` / `#sendMessageOnce` / `#sendUserMessage`, `acknowledgeFailedTurn` and
//! `interrupt` / `#interruptTurn` / `#steerAfterFailedStop` (`src/backend/agent-service.ts`), in the TypeScript order
//! and with its error texts.
//!
//! Owner: RT-WIRE3. Each channel is added to [`METHODS`] when its handler is registered here (the Tauri shell passes
//! only these names to the core).
use crate::error::{AgentError, AgentResult};
use crate::host::{AgentHost, ReportedError};
use crate::mailbox::Io;
use crate::mailbox::ops::EnqueueInput;
use crate::request::{IDENTIFIER_LIMIT, require_string, scoped_payload};
use crate::texts::text;
use crate::threads::store::ThreadRecord;
use crate::threads::tasks;
use codebot_bridge::server::Registry;
use codebot_runtime::agent_client::ContextCompaction;
use codebot_runtime::conversation_runtime::Target;
use codebot_runtime::display_references::{DisplayOptions, display_message_references};
use codebot_runtime::js_text::{js_trim, utf16_len};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::oneshot;

const SEND_MESSAGE: &str = "agent:send-message";
const ACKNOWLEDGE_FAILED_TURN: &str = "agent:acknowledge-failed-turn";
const INTERRUPT: &str = "agent:interrupt";

pub const METHODS: &[&str] = &[SEND_MESSAGE, ACKNOWLEDGE_FAILED_TURN, INTERRUPT];

/// `INPUT_LIMITS.attachments`.
const ATTACHMENTS_LIMIT: usize = 10;
/// `INPUT_LIMITS.messageText`.
const MESSAGE_TEXT_LIMIT: usize = 100_000;
/// `USER_SEND_RETRY_WINDOW_MS`: how long a client message id gives the receipt of its first send.
const USER_SEND_RETRY_WINDOW_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
const COMMAND_KEY_PREFIX: &str = "user-command:";
/// `FROM_CHROME_LIMIT`.
const FROM_CHROME_LIMIT: usize = 200;
const OTHER_DEVICE_LIMIT: usize = 200;

/// `SendMessageInput`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SendMessageInput {
    pub agent_id: String,
    pub text: String,
    pub attachment_draft_ids: Vec<String>,
    pub reply_to_message_id: Option<String>,
    pub client_message_id: Option<String>,
    pub task_id: Option<String>,
    pub voice_recording_draft_id: Option<String>,
    /// RT-WIRE3-B: the `relayed` of a live voice request (`#sendUserMessage(..., relayed)`, a `LiveVoiceRelayed`
    /// `{ shown, request, heard }`). Never read from a renderer input.
    pub relayed: Option<Value>,
    /// GAPS2: the `welcome` of `#sendUserMessage(.., welcome)` (the first message of a new agent). Never read from a
    /// renderer input.
    pub welcome: bool,
    pub plan_mode: bool,
    pub provider_starts_later: bool,
    /// The text is the late answer of a question: it does not close the other detached questions of the chat.
    pub late_answer: bool,
    /// The sender's own busy message choice (`"queue"` or `"steer"`). A remote viewer sends its app setting, so a chat
    /// on another computer acts as on this one. The agent's own setting still comes first; `None` uses the app setting.
    pub busy_message_mode: Option<String>,
    pub from_other_device: bool,
}

impl SendMessageInput {
    /// The input as another part of the host gives it (a JSON `SendMessageInput`; `null` is `undefined`).
    pub fn from_value(value: &Value) -> Self {
        let text_of = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        Self {
            agent_id: text_of("agentId").unwrap_or_default(),
            text: text_of("text").unwrap_or_default(),
            attachment_draft_ids: value
                .get("attachmentDraftIds")
                .and_then(Value::as_array)
                .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default(),
            reply_to_message_id: text_of("replyToMessageId"),
            client_message_id: text_of("clientMessageId"),
            task_id: text_of("taskId"),
            voice_recording_draft_id: text_of("voiceRecordingDraftId"),
            relayed: None, // RT-WIRE3-B
            welcome: false, // GAPS2
            plan_mode: value.get("planMode").and_then(Value::as_bool) == Some(true),
            provider_starts_later: false,
            late_answer: false,
            busy_message_mode: value
                .get("busyMessageMode")
                .and_then(Value::as_str)
                .filter(|mode| BUSY_MESSAGE_MODES.contains(mode))
                .map(str::to_string),
            from_other_device: false,
        }
    }
}

const BUSY_MESSAGE_MODES: [&str; 2] = ["queue", "steer"];

/// The state of the sends (`AgentService` fields).
#[derive(Default)]
pub struct Delivery {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// `#pendingUserSends`: the callers that wait for a send with the same idempotency key.
    pending_user_sends: SendWaiters,
    /// `#stoppedTurns`: the main-chat turn that a stop ended, by agent.
    stopped_turns: HashMap<String, String>,
    /// `#failedStops`: the turn whose stop failed, by `stopKey(agentId, taskId)`.
    failed_stops: HashMap<String, String>,
    /// `#steersAfterTurnStart`: the messages sent while the turn of their chat starts, in the order they were sent.
    late_steers: Vec<LateSteer>,
    /// `#fromChrome`: the deliveries sent from the app's browser bar (oldest first, at most [`FROM_CHROME_LIMIT`]).
    from_chrome: VecDeque<String>,
    from_other_device: VecDeque<String>,
    /// `#deliveryTimezones`: the time zone of the person who sent a delivery from another computer.
    timezones: codebot_runtime::routine_scheduler::DeliveryTimezones,
}

/// A message that joins the turn of its chat when that turn runs.
struct LateSteer {
    delivery_id: String,
    agent_id: String,
    task_id: Option<String>,
    thread_id: String,
    sent_mode: Option<String>,
}

impl Delivery {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `#deliveryTimezones.get(deliveryId)`.
    pub fn timezone(&self, delivery_id: &str) -> Option<String> {
        self.state().timezones.get(delivery_id).map(str::to_string)
    }

    /// `#fromChrome.has(deliveryId)`.
    pub fn from_chrome(&self, delivery_id: &str) -> bool {
        self.state().from_chrome.iter().any(|id| id == delivery_id)
    }

    pub fn from_other_device(&self, delivery_id: &str) -> bool {
        self.state().from_other_device.iter().any(|id| id == delivery_id)
    }

    fn note_from_other_device(&self, delivery_id: &str) {
        let mut state = self.state();
        state.from_other_device.push_back(delivery_id.to_string());
        while state.from_other_device.len() > OTHER_DEVICE_LIMIT {
            state.from_other_device.pop_front();
        }
    }

    /// `#noteFromChrome(deliveryIds)`: a JavaScript `Set` that drops its oldest ids past [`FROM_CHROME_LIMIT`].
    fn note_from_chrome(&self, delivery_ids: &[String]) {
        let mut state = self.state();
        for id in delivery_ids {
            if !state.from_chrome.contains(id) {
                state.from_chrome.push_back(id.clone());
            }
        }
        while state.from_chrome.len() > FROM_CHROME_LIMIT {
            state.from_chrome.pop_front();
        }
    }

    /// `#stoppedTurn(agentId, taskId)`.
    pub(crate) fn stopped_turn(&self, host: &Arc<AgentHost>, agent_id: &str, task_id: Option<&str>) -> Option<String> {
        match task_id {
            None => self.state().stopped_turns.get(agent_id).cloned(),
            Some(task_id) => tasks::stopped_turn(host, task_id),
        }
    }

    /// `#stopHolds(agentId, taskId, turnId)`: a stop ended this turn, and the stop did not fail.
    pub fn stop_holds(&self, host: &Arc<AgentHost>, agent_id: &str, task_id: Option<&str>, turn_id: &str) -> bool {
        let stopped = self.stopped_turn(host, agent_id, task_id);
        stopped.as_deref() == Some(turn_id)
            && self.state().failed_stops.get(&stop_key(agent_id, task_id)).map(String::as_str) != Some(turn_id)
    }
}

/// `stopKey(agentId, taskId)`.
fn stop_key(agent_id: &str, task_id: Option<&str>) -> String {
    match task_id {
        None => agent_id.to_string(),
        Some(task_id) => format!("{agent_id}\u{0}{task_id}"),
    }
}

/// `userSendKey(sender, agentId, clientMessageId)`.
pub fn user_send_key(sender: Option<&Value>, agent_id: &str, client_message_id: &str) -> String {
    let sender_id = sender.and_then(|sender| sender.get("id")).filter(|id| !id.is_null()).cloned().unwrap_or(Value::Null);
    let text = serde_json::to_string(&json!([sender_id, agent_id, client_message_id])).unwrap_or_default();
    format!("user-send:{}", codebot_runtime::thread_lifecycle::ctx::sha256_hex(&text))
}

/// A string of at most `INPUT_LIMITS.identifier` UTF-16 units, not empty.
fn identifier(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty() && utf16_len(text) <= IDENTIFIER_LIMIT)
}

/// `parseSendMessage(value)`: the checks in their order, with Electron's texts.
pub fn parse_send_message(value: &Value) -> AgentResult<SendMessageInput> {
    let object = value.as_object().ok_or_else(|| AgentError::invalid("Invalid send message request."))?;
    let drafts = match object.get("attachmentDraftIds") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(items)) if items.len() <= ATTACHMENTS_LIMIT => items
            .iter()
            .map(|item| item.as_str().filter(|text| utf16_len(text) <= IDENTIFIER_LIMIT).map(str::to_string))
            .collect::<Option<Vec<String>>>(),
        Some(_) => None,
    };
    let drafts = drafts.ok_or_else(|| AgentError::invalid("Invalid attachment drafts."))?;
    let message = object.get("text").and_then(Value::as_str).ok_or_else(|| AgentError::invalid("text is required."))?;
    if utf16_len(message) > MESSAGE_TEXT_LIMIT {
        return Err(AgentError::invalid(text("error.agent.messageTooLong")));
    }
    if js_trim(message).is_empty() && drafts.is_empty() {
        return Err(AgentError::invalid(text("error.agent.messageOrAttachmentRequired")));
    }
    let reply_to_message_id = match object.get("replyToMessageId") {
        None | Some(Value::Null) => None,
        Some(Value::String(reply)) if utf16_len(reply) <= IDENTIFIER_LIMIT => {
            Some(js_trim(reply).to_string()).filter(|reply| !reply.is_empty())
        }
        Some(_) => return Err(AgentError::invalid("Invalid reply target.")),
    };
    let client_message_id = match object.get("clientMessageId") {
        None => None,
        Some(id) => Some(identifier(id).ok_or_else(|| AgentError::invalid("Invalid client message id."))?.to_string()),
    };
    let task_id = match object.get("taskId") {
        None => None,
        Some(id) => Some(identifier(id).ok_or_else(|| AgentError::invalid("Invalid task id."))?.to_string()),
    };
    let voice_recording_draft_id = match object.get("voiceRecordingDraftId") {
        None => None,
        Some(id) => Some(
            identifier(id)
                .filter(|id| !drafts.iter().any(|draft| draft == id))
                .ok_or_else(|| AgentError::invalid("Invalid voice recording draft."))?
                .to_string(),
        ),
    };
    Ok(SendMessageInput {
        agent_id: require_string(object.get("agentId"), "agentId", IDENTIFIER_LIMIT)?,
        text: message.to_string(),
        attachment_draft_ids: drafts,
        reply_to_message_id,
        client_message_id,
        task_id,
        voice_recording_draft_id,
        relayed: None, // RT-WIRE3-B
        welcome: false, // GAPS2
        late_answer: false,
        plan_mode: match object.get("planMode") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(plan)) => *plan,
            Some(_) => return Err(AgentError::invalid("Invalid plan mode.")),
        },
        provider_starts_later: false,
        busy_message_mode: match object.get("busyMessageMode") {
            None | Some(Value::Null) => None,
            Some(Value::String(mode)) if BUSY_MESSAGE_MODES.contains(&mode.as_str()) => Some(mode.clone()),
            Some(_) => return Err(AgentError::invalid("Invalid busy message mode.")),
        },
        from_other_device: false,
    })
}

/// `parseInterrupt(value)`: the agent and the turn.
pub fn parse_interrupt(value: &Value) -> AgentResult<(String, String)> {
    let object = value.as_object().ok_or_else(|| AgentError::invalid("Invalid interrupt request."))?;
    Ok((
        require_string(object.get("agentId"), "agentId", IDENTIFIER_LIMIT)?,
        require_string(object.get("turnId"), "turnId", IDENTIFIER_LIMIT)?,
    ))
}

/// `parseAcknowledgeFailedTurn(value)`: the agent and the turn.
pub fn parse_acknowledge_failed_turn(value: &Value) -> AgentResult<(String, String)> {
    let object = value.as_object().ok_or_else(|| AgentError::invalid("Invalid failed turn acknowledgement."))?;
    Ok((
        require_string(object.get("agentId"), "agentId", IDENTIFIER_LIMIT)?,
        require_string(object.get("turnId"), "turnId", IDENTIFIER_LIMIT)?,
    ))
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    // `sendMessage: scopedHandler(parseSendMessage, { local: service.sendMessage(input, host.conversationSender()) })`.
    let sending = Arc::clone(host);
    registry.register(SEND_MESSAGE, move |call| {
        let host = Arc::clone(&sending);
        async move {
            host.remember(&call);
            let input = parse_send_message(&scoped_payload(&call.params)?)?;
            Ok(host
                .run(move |host| async move {
                    crate::startup::ready(&host).await;
                    if input.task_id.is_none() {
                        crate::goals::note_user_message(&host, &input.agent_id);
                    }
                    let sender = crate::identity::conversation_sender(&host).await?;
                    send_message(&host, input, sender, None, false).await
                })
                .await??)
        }
    });
    // `acknowledgeFailedTurn: scopedHandler(parseAcknowledgeFailedTurn, { local: service.acknowledgeFailedTurn(..) })`.
    let acknowledging = Arc::clone(host);
    registry.register(ACKNOWLEDGE_FAILED_TURN, move |call| {
        let host = Arc::clone(&acknowledging);
        async move {
            host.remember(&call);
            let (agent_id, turn_id) = parse_acknowledge_failed_turn(&scoped_payload(&call.params)?)?;
            host.run(move |host| async move { host.turns().acknowledge_failed_turn(&host, &agent_id, &turn_id) })
                .await?;
            Ok(Value::Null)
        }
    });
    // `interrupt: scopedHandler(parseInterrupt, { local: service.interrupt(agentId, turnId) })`.
    let interrupting = Arc::clone(host);
    registry.register(INTERRUPT, move |call| {
        let host = Arc::clone(&interrupting);
        async move {
            host.remember(&call);
            let (agent_id, turn_id) = parse_interrupt(&scoped_payload(&call.params)?)?;
            host.run(move |host| async move { interrupt(&host, &agent_id, &turn_id).await }).await??;
            Ok(Value::Null)
        }
    });
}

/// `AgentService.interrupt(agentId, turnId)` of the main chat: the stop is remembered (`#stoppedTurns`), the plan
/// continuation ends, then the turn stops; a stop that fails lets the next message steer the turn again.
pub async fn interrupt(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> AgentResult<()> {
    host.delivery().state().stopped_turns.insert(agent_id.to_string(), turn_id.to_string());
    crate::engine_routes::drain::end_plan_continuation(host, agent_id, None).await?;
    steer_after_failed_stop(host, agent_id, None, turn_id, interrupt_turn(host, agent_id, turn_id)).await.map(drop)
}

/// `#steerAfterFailedStop(agentId, taskId, turnId, stop)`: a stop that fails (or does not stop) is noted in
/// `#failedStops`, so the stop no longer holds the turn.
pub async fn steer_after_failed_stop(
    host: &Arc<AgentHost>,
    agent_id: &str,
    task_id: Option<&str>,
    turn_id: &str,
    stop: impl std::future::Future<Output = AgentResult<bool>>,
) -> AgentResult<bool> {
    let key = stop_key(agent_id, task_id);
    host.delivery().state().failed_stops.remove(&key);
    let stopped = stop.await;
    if !matches!(stopped, Ok(true)) {
        host.delivery().state().failed_stops.insert(key, turn_id.to_string());
    }
    stopped
}

/// `#interruptTurn(agentId, turnId)` of the main chat: the working Codex subagents of a turn that already ended, an
/// orphaned turn (only in the snapshot, or ended), or `turn/interrupt` to the provider. False when there is nothing to
/// stop.
pub async fn interrupt_turn(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> AgentResult<bool> {
    interrupt_turn_in(host, agent_id, turn_id, None).await
}

/// `AgentService.interrupt(agentId, turnId, executionThreadId)`: the turn of an execution thread (a channel member's
/// turn) stops. It is not remembered in `#stoppedTurns`; the plan continuation ends only for a thread of a task.
pub async fn interrupt_execution(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str, execution_thread: Option<&str>) -> AgentResult<()> {
    let Some(thread) = execution_thread.filter(|thread| !thread.is_empty()) else { return interrupt(host, agent_id, turn_id).await };
    let task_id = tasks::task_for_thread(host, thread)?;
    if task_id.is_some() {
        crate::engine_routes::drain::end_plan_continuation(host, agent_id, task_id.as_deref()).await?;
    }
    interrupt_turn_in(host, agent_id, turn_id, Some(thread)).await.map(drop)
}

/// `#interruptTurn(agentId, turnId, executionThreadId)`.
pub async fn interrupt_turn_in(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str, execution_thread: Option<&str>) -> AgentResult<bool> {
    stop_turn(host, agent_id, turn_id, execution_thread, None).await
}

pub async fn stop_main_turn_only(host: &Arc<AgentHost>, agent_id: &str, main_thread: &str, turn_id: &str) -> AgentResult<bool> {
    host.delivery().state().stopped_turns.insert(agent_id.to_string(), turn_id.to_string());
    steer_after_failed_stop(host, agent_id, None, turn_id, stop_turn(host, agent_id, turn_id, None, Some(main_thread))).await
}

async fn stop_turn(
    host: &Arc<AgentHost>,
    agent_id: &str,
    turn_id: &str,
    execution_thread: Option<&str>,
    only_main_turn_of: Option<&str>,
) -> AgentResult<bool> {
    crate::restart_resume::note_stopped(host, turn_id);
    let store = host.store()?;
    let agent = store.existing(agent_id)?;
    let turns = host.turns();
    let children = if execution_thread.is_some() { Vec::new() } else { turns.working_codex_children(host, agent_id, turn_id) };
    if !children.is_empty() && turns.turn_started_at(turn_id).is_none() {
        let mut failures = Vec::new();
        for (thread_id, child_turn_id, client) in &children {
            let params = json!({ "threadId": thread_id, "turnId": child_turn_id });
            if let Err(error) = provider_request(host, client, "turn/interrupt", params).await {
                failures.push(error);
            }
        }
        if failures.len() == children.len()
            && let Some(first) = failures.into_iter().next()
        {
            return Err(first);
        }
        return Ok(true);
    }
    if turns.turn_started_at(turn_id).is_none() && !turns.is_completing(turn_id) {
        let owner = host
            .conversation()
            .with(host, |runtime| runtime.head_with_turn(agent_id, turn_id))
            .map_err(AgentError::new)?;
        if (owner.is_none() && only_main_turn_of.is_none()) || turns.has_ended(turn_id) {
            let deliveries = host.mailbox().with(|mailbox| mailbox.find_deliveries_by_turn(agent_id, turn_id))?;
            if owner.is_some() || !deliveries.is_empty() {
                let owner_thread = execution_thread
                    .map(str::to_string)
                    .or_else(|| owner.as_ref().and_then(|owner| owner.get("threadId")).and_then(Value::as_str).map(str::to_string));
                let thread_id = match owner_thread {
                    Some(thread) => Some(thread),
                    None => match deliveries.first().and_then(|first| first.get("delivery")?.get("id")?.as_str()) {
                        Some(delivery_id) => crate::threads::deps::delivery_thread(host, delivery_id)?,
                        None => None,
                    },
                };
                turns.settle_orphaned_turn(host, agent_id, thread_id.as_deref(), turn_id, "interrupted").await;
                return Ok(true);
            }
        }
    }
    let agent_value = Value::Object(agent.clone());
    let client = host.providers().require_ready_client_for_agent(&agent_value).map_err(AgentError::from)?;
    let snapshot = host
        .conversation()
        .with(host, |runtime| runtime.head_with_turn(agent_id, turn_id))
        .map_err(AgentError::new)?;
    if execution_thread.is_none() && snapshot.is_none() {
        if only_main_turn_of.is_none() {
            return Ok(false);
        }
        if turns.is_completing(turn_id) {
            return Ok(true);
        }
    }
    let target_thread_id = execution_thread
        .map(str::to_string)
        .or_else(|| snapshot.as_ref().and_then(|snapshot| snapshot.get("threadId")).and_then(Value::as_str).map(str::to_string))
        .or_else(|| only_main_turn_of.map(str::to_string));
    let Some(session) = running_session(host, &agent, target_thread_id.as_deref())? else { return Ok(false) };
    host.images().interrupt(host, agent_id, &session, turn_id);
    let mut params = json!({ "threadId": session, "turnId": turn_id });
    if only_main_turn_of.is_some() && agent.get("provider").and_then(Value::as_str) == Some("claude") {
        params["keepsBackgroundWork"] = json!(true);
    }
    let response = provider_request(host, &client, "turn/interrupt", params).await?;
    let provider_runs_it = response.get("turnActive") != Some(&Value::Bool(false));
    let unseen = only_main_turn_of.is_some() && turn_was_never_seen(host, turn_id);
    if !provider_runs_it && (unseen || turn_runs_only_in_snapshot(host, agent_id, turn_id)?) {
        tracing::warn!(agent_id, turn_id, "Stop found a chat turn that its provider does not run. It ends as interrupted.");
        turns.settle_orphaned_turn(host, agent_id, target_thread_id.as_deref(), turn_id, "interrupted").await;
    }
    Ok(true)
}

/// `client.request(method, params, decodeRecordResponse)` on a provider client of the port table.
pub(crate) async fn provider_request(
    host: &Arc<AgentHost>,
    client: &crate::ports::SharedClient,
    method: &str,
    params: Value,
) -> AgentResult<Value> {
    let runtime_client = host
        .providers()
        .runtime_client(client)
        .ok_or_else(|| AgentError::new("The provider client has stopped."))?;
    let response = runtime_client
        .request(method, params, None)
        .await
        .map_err(|failure| AgentError::from(crate::providers::runtime::ProviderError::Client(failure)))?;
    Ok(if response.is_object() { response } else { json!({}) })
}

/// `#runningSession(agent, threadId)`: the routine session of the thread, else the provider's active session of it.
pub(crate) fn running_session(host: &Arc<AgentHost>, agent: &Map<String, Value>, thread_id: Option<&str>) -> AgentResult<Option<String>> {
    let agent_id = crate::store::agent::id(agent);
    let public_thread = thread_id.or_else(|| agent.get("threadId").and_then(Value::as_str));
    let Some(public_thread) = public_thread.filter(|thread| !thread.is_empty()) else { return Ok(None) };
    let routine = host
        .conversation()
        .with(host, |runtime| runtime.registry.routine_session(agent_id, public_thread))
        .map_err(AgentError::new)?;
    if routine.is_some() {
        return Ok(routine);
    }
    let provider = agent.get("provider").and_then(Value::as_str).unwrap_or_default();
    let session = host
        .store()?
        .database()
        .with(|db| codebot_db::thread_misc::ProviderSessions::new(db).active(public_thread, provider))?;
    Ok(session.and_then(|session| session.get("externalSessionId").and_then(Value::as_str).map(str::to_string)))
}

fn turn_was_never_seen(host: &Arc<AgentHost>, turn_id: &str) -> bool {
    let turns = host.turns();
    turns.turn_started_at(turn_id).is_none() && !turns.is_completing(turn_id) && !turns.has_ended(turn_id)
}

/// `#turnRunsOnlyInSnapshot(agentId, turnId)`.
fn turn_runs_only_in_snapshot(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> AgentResult<bool> {
    if !turn_was_never_seen(host, turn_id) {
        return Ok(false);
    }
    host.conversation()
        .with(host, |runtime| runtime.head_with_turn(agent_id, turn_id).is_some())
        .map_err(AgentError::new)
}

/// `#endDroppedTurns(provider)`: a restart of the provider waits for its turns. A turn that the app never saw start and
/// that the provider's client does not run ends as interrupted.
pub(crate) async fn end_dropped_turns(host: &Arc<AgentHost>, provider: &str) -> AgentResult<()> {
    let active = host.conversation().with(host, |runtime| runtime.active_snapshots()).map_err(AgentError::new)?;
    for (agent_id, snapshot) in active {
        let Some(turn_id) = codebot_runtime::snapshot_cache::active_turn_id(&snapshot) else { continue };
        let Some(agent) = host.store()?.get(&agent_id) else { continue };
        if agent.get("provider").and_then(Value::as_str) != Some(provider) || !turn_runs_only_in_snapshot(host, &agent_id, turn_id)? {
            continue;
        }
        let thread_id = snapshot.get("threadId").and_then(Value::as_str);
        let Some(session) = running_session(host, &agent, thread_id)? else { continue };
        let client = host.providers().client_for_agent(&Value::Object(agent)).and_then(|client| host.providers().runtime_client(&client));
        if client.and_then(|client| client.runs_turn(&session, turn_id)) != Some(false) {
            continue;
        }
        tracing::warn!(agent_id, turn_id, "A provider restart found a turn that its provider does not run. It ends as interrupted.");
        host.turns().settle_orphaned_turn(host, &agent_id, thread_id, turn_id, "interrupted").await;
    }
    Ok(())
}

/// `AgentService.sendMessage(input, sender, timezone, fromChrome)`: the receipt of the queued message.
pub async fn send_message(
    host: &Arc<AgentHost>,
    input: SendMessageInput,
    sender: Option<Value>,
    timezone: Option<String>,
    from_chrome: bool,
) -> AgentResult<Value> {
    let has_files = !input.attachment_draft_ids.is_empty() || input.voice_recording_draft_id.is_some();
    if clear_command(&input.text, has_files) {
        return run_command_once(host, &input, sender.as_ref(), ChatCommand::Clear).await;
    }
    if compact_command(&input.text, has_files)
        && (host_compacts(host, &input.agent_id) || command_was_run(host, &input, sender.as_ref()))
    {
        return run_command_once(host, &input, sender.as_ref(), ChatCommand::Compact).await;
    }
    let receipt = send_message_once(host, input, sender, timezone).await?;
    if from_chrome {
        host.delivery().note_from_chrome(&delivery_ids(&receipt));
    }
    Ok(receipt)
}

pub fn clear_command(text: &str, has_files: bool) -> bool {
    if has_files {
        return false;
    }
    matches!(js_trim(text).to_lowercase().as_str(), "/clear" | "/new" | "/reset")
}

pub fn compact_command(text: &str, has_files: bool) -> bool {
    !has_files && js_trim(text).eq_ignore_ascii_case("/compact")
}

/// `#reportsCompactions(agentId)`: the app hears of each compaction of the agent's session.
pub(crate) fn reports_compactions(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    let Some(agent) = host.store().ok().and_then(|store| store.get(agent_id)) else { return false };
    host.providers().client_for_agent(&Value::Object(agent)).is_some_and(|client| {
        let guard = client.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        use ContextCompaction::{Events, Handoff, Native};
        matches!(guard.capabilities().context_compaction, Some(Events | Handoff | Native))
    })
}

/// False for a provider with no compaction of the app: its own `/compact` command gets the text.
pub(crate) fn host_compacts(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    let Some(agent) = host.store().ok().and_then(|store| store.get(agent_id)) else { return false };
    host.providers().client_for_agent(&Value::Object(agent)).is_some_and(|client| {
        let guard = client.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        !matches!(guard.capabilities().context_compaction, None | Some(ContextCompaction::Unsupported))
    })
}

#[derive(Clone, Copy)]
enum ChatCommand {
    Clear,
    Compact,
}

fn command_key(input: &SendMessageInput, sender: Option<&Value>) -> Option<String> {
    let send = user_send_key(sender, &input.agent_id, input.client_message_id.as_deref()?);
    let text = json!([send, input.task_id]).to_string();
    Some(format!("{COMMAND_KEY_PREFIX}{}", codebot_runtime::thread_lifecycle::ctx::sha256_hex(&text)))
}

fn command_was_run(host: &Arc<AgentHost>, input: &SendMessageInput, sender: Option<&Value>) -> bool {
    command_key(input, sender).is_some_and(|key| {
        host.mailbox().with(|mailbox| mailbox.command_message_id(&key, now_ms() - USER_SEND_RETRY_WINDOW_MS)).is_some()
    })
}

async fn run_command_once(
    host: &Arc<AgentHost>,
    input: &SendMessageInput,
    sender: Option<&Value>,
    command: ChatCommand,
) -> AgentResult<Value> {
    let Some(key) = command_key(input, sender) else { return run_command(host, input, command).await };
    let waiting = join_or_start(&mut host.delivery().state().pending_user_sends, &key);
    if let Some(receiver) = waiting {
        return receiver.await.unwrap_or_else(|_| Err(AgentError::text("error.app.notReady")));
    }
    let mut in_flight = SendInFlight { host: Arc::clone(host), key: key.clone(), result: None };
    let earlier = host.mailbox().with(|mailbox| mailbox.command_message_id(&key, now_ms() - USER_SEND_RETRY_WINDOW_MS));
    let known = earlier.is_some();
    let result = match earlier {
        Some(message_id) => Ok(json!({ "messageId": message_id, "deliveries": [] })),
        None => run_command(host, input, command).await,
    };
    if let Ok(receipt) = &result
        && !known
    {
        let message_id = receipt["messageId"].as_str().unwrap_or_default();
        let saved = host.mailbox().with(|mailbox| {
            mailbox.note_command(COMMAND_KEY_PREFIX, &key, message_id, now_ms(), now_ms() - USER_SEND_RETRY_WINDOW_MS)
        });
        if let Err(error) = saved {
            tracing::warn!(error = %error.message, "The receipt of a chat command was not saved.");
        }
    }
    in_flight.result = Some(result.clone());
    result
}

async fn run_command(host: &Arc<AgentHost>, input: &SendMessageInput, command: ChatCommand) -> AgentResult<Value> {
    match command {
        ChatCommand::Clear => run_clear_command(host, input).await,
        ChatCommand::Compact => run_compact_command(host, input).await,
    }
}

async fn run_compact_command(host: &Arc<AgentHost>, input: &SendMessageInput) -> AgentResult<Value> {
    match &input.task_id {
        Some(task_id) => crate::threads::deps::compact_task_context(host, &input.agent_id, task_id).await?,
        None => crate::lifecycle::context::compact_agent_context(host, &input.agent_id).await?,
    }
    let message_id = input.client_message_id.clone().unwrap_or_else(crate::files::random_uuid);
    Ok(json!({ "messageId": message_id, "deliveries": [] }))
}

async fn run_clear_command(host: &Arc<AgentHost>, input: &SendMessageInput) -> AgentResult<Value> {
    let marker_id = match &input.task_id {
        Some(task_id) => crate::lifecycle::context::clear_task_context(host, &input.agent_id, task_id).await?,
        None => crate::lifecycle::context::clear_main_context(host, &input.agent_id, &[]).await?,
    };
    let message_id = marker_id
        .or_else(|| input.client_message_id.clone())
        .unwrap_or_else(crate::files::random_uuid);
    Ok(json!({ "messageId": message_id, "deliveries": [] }))
}

/// The ids of `receipt.deliveries`.
fn delivery_ids(receipt: &Value) -> Vec<String> {
    receipt
        .get("deliveries")
        .and_then(Value::as_array)
        .map(|deliveries| deliveries.iter().filter_map(|delivery| delivery.get("id")?.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |since| since.as_millis() as f64)
}

type SendWaiters = HashMap<String, Vec<oneshot::Sender<AgentResult<Value>>>>;

fn join_or_start(sends: &mut SendWaiters, key: &str) -> Option<oneshot::Receiver<AgentResult<Value>>> {
    let Some(waiters) = sends.get_mut(key) else {
        sends.insert(key.to_string(), Vec::new());
        return None;
    };
    let (sender, receiver) = oneshot::channel();
    waiters.push(sender);
    Some(receiver)
}

struct SendInFlight {
    host: Arc<AgentHost>,
    key: String,
    result: Option<AgentResult<Value>>,
}

impl Drop for SendInFlight {
    fn drop(&mut self) {
        let waiters = self.host.delivery().state().pending_user_sends.remove(&self.key).unwrap_or_default();
        let Some(result) = &self.result else { return };
        for waiter in waiters {
            let _ = waiter.send(result.clone());
        }
    }
}

/// `#sendMessageOnce(input, sender, timezone)`: a client message id sends once; a second send with the same id (while
/// the first runs, or within a day) gets the first receipt.
async fn send_message_once(
    host: &Arc<AgentHost>,
    input: SendMessageInput,
    sender: Option<Value>,
    timezone: Option<String>,
) -> AgentResult<Value> {
    let Some(client_message_id) = input.client_message_id.clone() else {
        return send_user_message(host, &input, sender.as_ref(), timezone.as_deref(), None).await;
    };
    let key = user_send_key(sender.as_ref(), &input.agent_id, &client_message_id);
    let waiting = join_or_start(&mut host.delivery().state().pending_user_sends, &key);
    if let Some(receiver) = waiting {
        return receiver.await.unwrap_or_else(|_| Err(AgentError::text("error.app.notReady")));
    }
    let mut in_flight = SendInFlight { host: Arc::clone(host), key: key.clone(), result: None };
    let stored = host.mailbox().with(|mailbox| {
        mailbox.forget_idempotency_keys("user-send:", now_ms() - USER_SEND_RETRY_WINDOW_MS);
        mailbox.receipt_for_key(&key)
    });
    let result = match stored {
        Ok(Some(stored)) => Ok(stored),
        Ok(None) => send_user_message(host, &input, sender.as_ref(), timezone.as_deref(), Some(&key)).await,
        Err(error) => Err(error),
    };
    in_flight.result = Some(result.clone());
    result
}

/// A provider that runs the tools of the owner's servers in its own process takes no message of a limited person while
/// the agent has such tools ([`crate::external_tools`]).
fn refuse_external_tools_for_limited(host: &Arc<AgentHost>, agent_id: &str, _provider: &str, sender: Option<&Value>) -> AgentResult<()> {
    let Some(id) = sender.and_then(|sender| sender.get("id")).and_then(Value::as_str) else { return Ok(()) };
    if crate::external_tools::refuses(host, agent_id, &[id.to_string()]) {
        return Err(AgentError::new(crate::external_tools::text()));
    }
    Ok(())
}

/// `#sendUserMessage(input, sender, timezone, idempotencyKey)` of a person's message (not a welcome, an agent setup,
/// a relayed voice message or a late answer).
async fn send_user_message(
    host: &Arc<AgentHost>,
    input: &SendMessageInput,
    sender: Option<&Value>,
    timezone: Option<&str>,
    idempotency_key: Option<&str>,
) -> AgentResult<Value> {
    let agent_ids = [input.agent_id.clone()];
    let prepared = host.mailbox().with(|mailbox| mailbox.prepare_delivery(&agent_ids))?;
    if host.lifecycle().is_pending(&input.agent_id) {
        return Err(AgentError::new(crate::texts::text_with(
            "error.agent.unknown",
            &[("id", crate::texts::Param::Text(&input.agent_id))],
        )));
    }
    let store = host.store()?;
    let agent = store.get_or_create(&input.agent_id, None, None).await?;
    let agent_id = crate::store::agent::id(&agent).to_string();
    let provider = crate::providers::runtime::provider_for_agent(&Value::Object(agent.clone()));
    refuse_external_tools_for_limited(host, &agent_id, &provider, sender)?;
    if input.provider_starts_later && crate::providers::model_choice::provider_available(host, &provider) {
        start_provider_later(host, &provider)?;
    } else {
        ensure_provider(host, &provider).await?;
    }
    host.mailbox().with(|mailbox| mailbox.validate_delivery(&prepared))?;
    let task = match &input.task_id {
        Some(task_id) => Some(find_task(host, &agent, &agent_id, task_id)?),
        None => None,
    };
    let receipt = host
        .mailbox()
        .enqueue(
            EnqueueInput {
                sender: json!({ "kind": "user" }),
                sender_member: sender.cloned(),
                task_id: task.as_ref().map(|task| task.task_id.clone()),
                recipient_agent_ids: vec![agent_id.clone()],
                text: input.text.clone(),
                draft_ids: Some(input.attachment_draft_ids.clone()),
                voice_recording_draft_id: input.voice_recording_draft_id.clone(),
                reply_to_message_id: input.reply_to_message_id.clone(),
                idempotency_key: idempotency_key.map(str::to_string),
                welcome: input.welcome, // GAPS2
                ..EnqueueInput::default()
            },
            Io::Spawn,
        )
        .await?;
    let queued = delivery_ids(&receipt).into_iter().next();
    let context = match &queued {
        Some(id) => host.mailbox().with(|mailbox| mailbox.get_delivery(id))?,
        None => None,
    };
    let Some(delivery) = context.as_ref().and_then(|context| context.get("delivery")).cloned() else {
        return Err(AgentError::text("error.agent.queuedMessageCreateFailed"));
    };
    let delivery_id = delivery.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
    crate::live_voice::record_relayed(host, &delivery_id, input.relayed.as_ref()); // RT-WIRE3-B
    if input.plan_mode && provider == "claude" {
        crate::plan_mode::mark(host, std::slice::from_ref(&delivery_id));
    }
    if let Some(task) = &task
        && matches!(tasks::thread_id(host, &task.task_id), Ok(None))
    {
        crate::mailbox::queue_controls::cancel(host, &agent_id, &delivery_id)
            .map_err(|failure| AgentError::new(failure.message))?;
        if let Some(key) = idempotency_key {
            host.mailbox().with(|mailbox| mailbox.forget_idempotency_key(key));
        }
        return Err(AgentError::text("error.backend.threadArchived"));
    }
    if let Some(timezone) = timezone {
        host.delivery().state().timezones.note(&delivery_id, timezone);
    }
    if input.from_other_device {
        host.delivery().note_from_other_device(&delivery_id);
    }
    let target_thread_id = match &task {
        Some(task) => Some(task.thread_id.clone()),
        None => agent.get("threadId").and_then(Value::as_str).map(str::to_string),
    };
    let shown = async {
        let (target, snapshot) = live_snapshot(host, &agent_id, target_thread_id.as_deref())?;
        let snapshot = if task.is_none() { sync_live_snapshot(host, &target, snapshot)? } else { snapshot };
        if task.is_none() && !input.welcome {
            update_preview(host, &store, &agent_id, &delivery);
        }
        let waiting_turn_id = codebot_runtime::snapshot_cache::active_turn_id(&snapshot).map(str::to_string);
        let task_id = task.as_ref().map(|task| task.task_id.clone());
        let release = {
            let host = Arc::clone(host);
            let agent_id = agent_id.clone();
            let thread_id = target_thread_id.clone();
            let welcome = input.welcome || input.late_answer;
            move || {
                release_questions(&host, &agent_id, task_id.as_deref(), thread_id.as_deref(), waiting_turn_id.as_deref(), welcome)
            }
        };
        let sent_mode = input.busy_message_mode.as_deref();
        if provider == "claude" {
            steer_when_busy(host, &agent, task.as_ref(), &snapshot, &delivery_id, sent_mode, false, Some(Box::new(release))).await;
        } else {
            release();
            steer_when_busy(host, &agent, task.as_ref(), &snapshot, &delivery_id, sent_mode, false, None).await;
        }
        if task.is_none() {
            crate::lifecycle::emit_agents_changed(host)?;
            host.conversation()
                .with(host, |runtime| runtime.emit_conversation(&target, None, None))
                .and_then(|emitted| emitted)
                .map_err(AgentError::new)?;
        }
        Ok::<(), AgentError>(())
    };
    if let Err(error) = shown.await {
        tracing::warn!(%agent_id, error = %error.message, "A queued message is not in the chat yet.");
    }
    crate::mailbox::sync::emit_queue(host, &agent_id);
    host.usage_limits().retry(&agent_id);
    host.schedule_drain(&agent_id);
    if !input.welcome {
        let message_id = receipt.get("messageId").and_then(Value::as_str).unwrap_or_default();
        host.message_received(std::slice::from_ref(&agent_id), None, message_id, &input.text, None);
    }
    Ok(receipt)
}

fn start_provider_later(host: &Arc<AgentHost>, provider: &str) -> AgentResult<()> {
    host.providers().require_provider_on(provider).map_err(|error| AgentError::new(error.message()))?;
    let provider = provider.to_string();
    host.spawn(move |host| async move {
        if let Err(error) = host.providers().ensure_provider(&provider).await {
            tracing::warn!(provider, error = %error.message(), "The provider of a new agent did not start.");
        }
    });
    Ok(())
}

/// `#providers.ensureProvider(provider)`, where a sign-in that waits for its recheck does not fail the send (the
/// failure is then the provider's own status message).
async fn ensure_provider(host: &Arc<AgentHost>, provider: &str) -> AgentResult<()> {
    let providers = host.providers();
    let Err(error) = providers.ensure_provider(provider).await else {
        return Ok(());
    };
    let message = error.message();
    let status = providers.status();
    let shown = status
        .get("providers")
        .and_then(Value::as_array)
        .and_then(|rows| rows.iter().find(|row| row.get("id").and_then(Value::as_str) == Some(provider)))
        .and_then(|row| row.get("message"))
        .and_then(Value::as_str);
    if providers.sign_in_recheck_pending(provider) && providers.sign_in_required(provider) && shown == Some(message.as_str()) {
        return Ok(());
    }
    Err(AgentError::from(error))
}

/// `find message task`: a closed thread of a project agent opens again; the thread must be open.
fn find_task(host: &Arc<AgentHost>, agent: &Map<String, Value>, agent_id: &str, task_id: &str) -> AgentResult<ThreadRecord> {
    if agent.contains_key("projectId") && tasks::has(host, agent_id, task_id)? {
        let known = tasks::require(host, agent_id, task_id)?;
        if known.closed_at.is_some() {
            tasks::reopen(host, &known)?;
        }
    }
    tasks::require_open(host, agent_id, task_id)
}

/// `#conversation.ensureSnapshot(agentId, threadId)`: the live snapshot and its place in the cache.
fn live_snapshot(host: &Arc<AgentHost>, agent_id: &str, thread_id: Option<&str>) -> AgentResult<(Target, Value)> {
    host.conversation()
        .with(host, |runtime| {
            let snapshot = runtime.ensure_snapshot(agent_id, thread_id)?;
            Ok((crate::conversation::live_target(runtime, agent_id, thread_id), snapshot))
        })
        .and_then(|found: Result<(Target, Value), String>| found)
        .map_err(AgentError::new)
}

/// `#mailboxSync.syncMailboxMessages(snapshot)` on the live snapshot (synced outside the conversation lock, as the
/// mailbox sync reads the conversation itself).
fn sync_live_snapshot(host: &Arc<AgentHost>, target: &Target, mut snapshot: Value) -> AgentResult<Value> {
    crate::mailbox::sync::sync_mailbox_messages(host, &mut snapshot);
    let stored = snapshot.clone();
    host.conversation().with(host, |runtime| runtime.edit_snapshot(target, |live| *live = stored)).map_err(AgentError::new)?;
    Ok(snapshot)
}

/// `#store.updatePreview(agentId, displayMessageReferences(..) || attachment names)`; a failure is reported
/// (`message_preview_failed`), not thrown.
fn update_preview(host: &Arc<AgentHost>, store: &crate::store::AgentStore, agent_id: &str, delivery: &Value) {
    let attachments: Vec<(String, String)> = delivery
        .get("attachments")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    let field = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
                    (field("id"), field("name"))
                })
                .collect()
        })
        .unwrap_or_default();
    let names: HashMap<String, String> = store
        .list()
        .iter()
        .map(|agent| {
            let name = agent.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
            (crate::store::agent::id(agent).to_string(), name)
        })
        .collect();
    let message = delivery.get("text").and_then(Value::as_str).unwrap_or_default();
    let options = DisplayOptions { file_headings: false, ..DisplayOptions::default() };
    let shown = display_message_references(&host.parts().redactor(), message, &attachments, &names, &options);
    let preview = if shown.is_empty() {
        attachments.iter().map(|(_, name)| name.as_str()).collect::<Vec<_>>().join(", ")
    } else {
        shown
    };
    if let Err(error) = store.update_preview(agent_id, &preview) {
        host.emit_error("message_preview_failed", &ReportedError::from(&error), Some(agent_id), None, None);
    }
}

/// `releaseQuestions` of `#sendUserMessage`: the person's message closes the questions that no turn waits for, and
/// releases the ones of the turn it answers (unless a stop ended that turn).
fn release_questions(
    host: &Arc<AgentHost>,
    agent_id: &str,
    task_id: Option<&str>,
    thread_id: Option<&str>,
    waiting_turn_id: Option<&str>,
    welcome: bool,
) {
    let Some(thread_id) = thread_id else { return };
    let closed = if welcome {
        Ok(())
    } else {
        crate::attention::step(host, |registry, ports| {
            registry.close_detached_for_user_message(ports, agent_id, thread_id);
        })
    };
    if let Err(error) = closed {
        tracing::warn!(agent_id, error = %error.message, "The questions of the chat were not closed.");
    }
    if let Some(turn_id) = waiting_turn_id
        && !host.delivery().stop_holds(host, agent_id, task_id, turn_id)
    {
        let released = crate::attention::step(host, |registry, ports| {
            registry.release_for_user_message(ports, agent_id, thread_id, turn_id);
        });
        if let Err(error) = released {
            tracing::warn!(agent_id, error = %error.message, "The questions of the turn were not released.");
        }
    }
}

/// The work that runs after the steer (or at once when the message is not steered).
type AfterSteer = Option<Box<dyn FnOnce() + Send>>;

fn run_after_steer(after_steer: AfterSteer) {
    if let Some(after_steer) = after_steer {
        after_steer();
    }
}

/// `#busyMessageMode()` under `agent.busyMessageMode`: `"steer"` or `"queue"` (the app setting; `"steer"` when the
/// app does not answer).
pub(crate) async fn busy_message_mode(host: &Arc<AgentHost>, agent: &Map<String, Value>) -> String {
    busy_message_mode_for(host, agent, None).await
}

/// [`busy_message_mode`] for one send: the agent's setting, else the sender's choice, else the app setting.
pub(crate) async fn busy_message_mode_for(host: &Arc<AgentHost>, agent: &Map<String, Value>, sent: Option<&str>) -> String {
    if let Some(mode) = chosen_busy_mode(agent, sent) {
        return mode.to_string();
    }
    crate::tools::app::call(host, "app:get-busy-message-mode", Value::Null)
        .await
        .ok()
        .and_then(|answer| answer.get("mode").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| "steer".to_string())
}

/// The busy message mode that the agent or the sender chose, without the app setting.
fn chosen_busy_mode<'a>(agent: &'a Map<String, Value>, sent: Option<&'a str>) -> Option<&'a str> {
    agent.get("busyMessageMode").and_then(Value::as_str).or(sent)
}

/// `#markSteerFallback(agentId, deliveryId, reason)`: the queue row says why the message waits. A failure is logged.
fn mark_steer_fallback(host: &Arc<AgentHost>, agent_id: &str, delivery_id: &str, reason: &str) {
    if let Err(error) = host.mailbox().with(|mailbox| mailbox.mark_steer_fallback(delivery_id, reason)) {
        tracing::warn!(agent_id, error = %error.message, "Could not record why a message waits in the queue.");
    }
}

/// `#steerWhenBusy(agent, task, snapshot, deliveryId, explain: true, wait, afterSteer)`: a message sent while a turn runs
/// joins that turn (`#steerSentMessage`, `QueueControls.steer`) when the agent steers busy messages, its model steers and
/// the turn is not a routine run. Else the message waits in the queue, and its row says why. While the turn starts, the
/// message waits for it ([`observe`]). Without `wait` the steer itself runs on the agent thread after the send answers
/// (`Effect.forkIn`).
#[allow(clippy::too_many_arguments)]
async fn steer_when_busy(
    host: &Arc<AgentHost>,
    agent: &Map<String, Value>,
    task: Option<&ThreadRecord>,
    snapshot: &Value,
    delivery_id: &str,
    sent_mode: Option<&str>,
    wait: bool,
    after_steer: AfterSteer,
) {
    let agent_id = crate::store::agent::id(agent).to_string();
    let task_id = task.map(|task| task.task_id.as_str());
    let chat = snapshot.get("threadId").and_then(Value::as_str);
    let mut active = codebot_runtime::snapshot_cache::active_turn_id(snapshot).map(str::to_string);
    let starting = active.is_none() && host.mailbox().with(|mailbox| mailbox.lane_active(&agent_id, task_id));
    if active.is_none() && !starting {
        return run_after_steer(after_steer);
    }
    let steers = busy_message_mode_for(host, agent, sent_mode).await == "steer";
    if let Some(thread_id) = chat.filter(|_| starting && steers) {
        // The turn can have started while the app answered with its setting.
        active = running_turn(host, &agent_id, thread_id);
        if active.is_none() {
            host.delivery().state().late_steers.push(LateSteer {
                delivery_id: delivery_id.to_string(),
                agent_id: agent_id.clone(),
                task_id: task_id.map(str::to_string),
                thread_id: thread_id.to_string(),
                sent_mode: sent_mode.map(str::to_string),
            });
        }
    }
    let Some(turn_id) = active.filter(|turn_id| !host.delivery().stop_holds(host, &agent_id, task_id, turn_id)) else {
        return run_after_steer(after_steer);
    };
    let model = crate::engine_routes::drain::model_for_turn(host, &agent_id, &turn_id)
        .ok()
        .flatten()
        .unwrap_or_else(|| agent.get("model").and_then(Value::as_str).unwrap_or_default().to_string());
    let provider = crate::providers::runtime::provider_for_agent(&Value::Object(agent.clone()));
    if !crate::queue_steer::agent_steers_turns(&provider, &model, &crate::status::list_models(host)) {
        if steers {
            mark_steer_fallback(host, &agent_id, delivery_id, "provider-unsupported");
        }
        return run_after_steer(after_steer);
    }
    // `#routineRunsIn(agent, task?.threadId ?? null)`.
    let routine_thread = task.map(|task| task.thread_id.as_str()).or_else(|| agent.get("threadId").and_then(Value::as_str));
    let routine = routine_thread.is_some_and(|thread_id| {
        host.conversation()
            .with(host, |runtime| runtime.registry.routine_session(&agent_id, thread_id))
            .ok()
            .flatten()
            .is_some()
    });
    if routine {
        if steers {
            mark_steer_fallback(host, &agent_id, delivery_id, "steer-failed");
        }
        return run_after_steer(after_steer);
    }
    if !steers {
        return run_after_steer(after_steer);
    }
    let thread_id = chat.or_else(|| agent.get("threadId").and_then(Value::as_str)).map(str::to_string);
    if wait {
        steer_sent_message(host, &agent_id, thread_id.as_deref(), delivery_id, &turn_id).await;
        return run_after_steer(after_steer);
    }
    let delivery_id = delivery_id.to_string();
    let pending = Arc::new(Mutex::new(after_steer));
    let later = Arc::clone(&pending);
    let started = host.spawn(move |host| async move {
        steer_sent_message(&host, &agent_id, thread_id.as_deref(), &delivery_id, &turn_id).await;
        run_after_steer(later.lock().unwrap_or_else(PoisonError::into_inner).take());
    });
    if !started {
        run_after_steer(pending.lock().unwrap_or_else(PoisonError::into_inner).take());
    }
}

/// `#steerSentMessage(agent, threadId, deliveryId, turnId, explain: true)`: `QueueControls.steer` with the busy-mode
/// flag. When the steer fails and the turn still runs, the queue row says that the steer failed.
async fn steer_sent_message(host: &Arc<AgentHost>, agent_id: &str, thread_id: Option<&str>, delivery_id: &str, turn_id: &str) {
    let input = json!({ "agentId": agent_id, "deliveryId": delivery_id, "expectedTurnId": turn_id });
    let Err(failure) = crate::queue_steer::steer(host, &input, true).await else { return };
    tracing::warn!(agent_id, error = %failure.message, "A message sent to steer the running turn waits in the queue.");
    let still_running = live_snapshot(host, agent_id, thread_id)
        .ok()
        .and_then(|(_, snapshot)| codebot_runtime::snapshot_cache::active_turn_id(&snapshot).map(str::to_string))
        .is_some_and(|active| active == turn_id);
    if !still_running {
        return;
    }
    mark_steer_fallback(host, agent_id, delivery_id, "steer-failed");
    crate::mailbox::sync::emit_queue(host, agent_id);
}

/// The turn that the live chat of the thread runs.
fn running_turn(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> Option<String> {
    let (_, snapshot) = live_snapshot(host, agent_id, Some(thread_id)).ok()?;
    codebot_runtime::snapshot_cache::active_turn_id(&snapshot).map(str::to_string)
}

/// The message waits in the queue, and nothing says that it could not join a turn.
fn may_join(host: &Arc<AgentHost>, delivery_id: &str) -> bool {
    let context = host.mailbox().with(|mailbox| mailbox.get_delivery(delivery_id)).ok().flatten();
    context.is_some_and(|context| context["delivery"]["status"] == "queued" && context["delivery"]["steerFallback"].is_null())
}

/// `#steerAfterTurnStart(agentId, threadId)`: the messages sent while this turn started join it, in their order.
pub(crate) fn observe(host: &Arc<AgentHost>, event: &Value) {
    if event["type"] != "turn-started" {
        return;
    }
    let mut late = std::mem::take(&mut host.delivery().state().late_steers);
    late.retain(|steer| may_join(host, &steer.delivery_id));
    let (joining, later): (Vec<_>, Vec<_>) =
        late.into_iter().partition(|steer| event["agentId"] == *steer.agent_id && event["threadId"] == *steer.thread_id);
    host.delivery().state().late_steers = later;
    if !joining.is_empty() {
        host.spawn(move |host| async move {
            for steer in joining {
                steer_started_turn(&host, &steer).await;
            }
        });
    }
}

/// `#steerStartedTurn(agentId, threadId, deliveryId, taskId)`.
async fn steer_started_turn(host: &Arc<AgentHost>, steer: &LateSteer) {
    let Some(agent) = host.store().ok().and_then(|store| store.get(&steer.agent_id)) else { return };
    let task = steer.task_id.as_deref().map(|task_id| tasks::require_open(host, &steer.agent_id, task_id)).transpose();
    let (Ok(task), Ok((_, snapshot))) = (task, live_snapshot(host, &steer.agent_id, Some(&steer.thread_id))) else { return };
    if may_join(host, &steer.delivery_id) {
        let sent_mode = steer.sent_mode.as_deref();
        steer_when_busy(host, &agent, task.as_ref(), &snapshot, &steer.delivery_id, sent_mode, true, None).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invalid(value: Value) -> String {
        parse_send_message(&value).unwrap_err().message
    }

    #[test]
    fn the_send_message_checks_are_the_ones_of_electron_in_their_order() {
        assert_eq!(invalid(json!("text")), "Invalid send message request.");
        assert_eq!(invalid(json!({ "attachmentDraftIds": "a" })), "Invalid attachment drafts.");
        let eleven: Vec<String> = (0..11).map(|n| n.to_string()).collect();
        assert_eq!(invalid(json!({ "attachmentDraftIds": eleven })), "Invalid attachment drafts.");
        assert_eq!(invalid(json!({ "attachmentDraftIds": ["x".repeat(129)] })), "Invalid attachment drafts.");
        assert_eq!(invalid(json!({ "agentId": "a" })), "text is required.");
        assert_eq!(invalid(json!({ "text": "x".repeat(100_001) })), text("error.agent.messageTooLong"));
        assert_eq!(invalid(json!({ "text": " \n" })), text("error.agent.messageOrAttachmentRequired"));
        assert_eq!(invalid(json!({ "text": "hi", "replyToMessageId": 3 })), "Invalid reply target.");
        assert_eq!(invalid(json!({ "text": "hi", "clientMessageId": "" })), "Invalid client message id.");
        assert_eq!(invalid(json!({ "text": "hi", "clientMessageId": null })), "Invalid client message id.");
        assert_eq!(invalid(json!({ "text": "hi", "taskId": "" })), "Invalid task id.");
        assert_eq!(
            invalid(json!({ "text": "hi", "attachmentDraftIds": ["d"], "voiceRecordingDraftId": "d" })),
            "Invalid voice recording draft."
        );
        assert_eq!(invalid(json!({ "text": "hi" })), "agentId is required.");
    }

    #[test]
    fn a_send_message_input_keeps_what_electron_keeps() {
        let input = parse_send_message(&json!({
            "agentId": "a",
            "text": "",
            "attachmentDraftIds": ["d"],
            "replyToMessageId": "  ",
            "clientMessageId": "c",
        }))
        .unwrap();
        assert_eq!(
            input,
            SendMessageInput {
                agent_id: "a".into(),
                text: String::new(),
                attachment_draft_ids: vec!["d".into()],
                reply_to_message_id: None,
                client_message_id: Some("c".into()),
                task_id: None,
                voice_recording_draft_id: None,
                relayed: None, // RT-WIRE3-B
                welcome: false, // GAPS2
                plan_mode: false,
                provider_starts_later: false,
                late_answer: false,
                busy_message_mode: None,
                from_other_device: false,
            }
        );
        let replied = parse_send_message(&json!({ "agentId": "a", "text": "hi", "replyToMessageId": " m1 " })).unwrap();
        assert_eq!(replied.reply_to_message_id.as_deref(), Some("m1"));
        assert!(replied.attachment_draft_ids.is_empty());
        assert_eq!(SendMessageInput::from_value(&json!({ "agentId": "a", "text": "hi", "taskId": "t" })).task_id.as_deref(), Some("t"));
    }

    #[test]
    fn a_send_keeps_the_senders_busy_message_mode() {
        let queued = parse_send_message(&json!({ "agentId": "a", "text": "hi", "busyMessageMode": "queue" })).unwrap();
        assert_eq!(queued.busy_message_mode.as_deref(), Some("queue"));
        assert_eq!(parse_send_message(&json!({ "agentId": "a", "text": "hi", "busyMessageMode": null })).unwrap().busy_message_mode, None);
        assert_eq!(invalid(json!({ "agentId": "a", "text": "hi", "busyMessageMode": "drop" })), "Invalid busy message mode.");
        let from_value = SendMessageInput::from_value(&json!({ "agentId": "a", "text": "hi", "busyMessageMode": "queue" }));
        assert_eq!(from_value.busy_message_mode.as_deref(), Some("queue"));
    }

    #[test]
    fn the_agent_setting_comes_before_the_senders_busy_message_mode() {
        let plain = Map::new();
        assert_eq!(chosen_busy_mode(&plain, Some("queue")), Some("queue"));
        assert_eq!(chosen_busy_mode(&plain, None), None);
        let mut steering = Map::new();
        steering.insert("busyMessageMode".into(), json!("steer"));
        assert_eq!(chosen_busy_mode(&steering, Some("queue")), Some("steer"));
    }

    #[test]
    fn the_failed_turn_acknowledgement_checks() {
        let message = |value: Value| parse_acknowledge_failed_turn(&value).unwrap_err().message;
        assert_eq!(message(json!([])), "Invalid failed turn acknowledgement.");
        assert_eq!(message(json!({ "turnId": "t" })), "agentId is required.");
        assert_eq!(message(json!({ "agentId": "a" })), "turnId is required.");
        assert_eq!(parse_acknowledge_failed_turn(&json!({ "agentId": "a", "turnId": "t" })).unwrap(), ("a".into(), "t".into()));
    }

    #[test]
    fn the_interrupt_checks() {
        let message = |value: Value| parse_interrupt(&value).unwrap_err().message;
        assert_eq!(message(json!("a")), "Invalid interrupt request.");
        assert_eq!(message(json!({ "turnId": "t" })), "agentId is required.");
        assert_eq!(message(json!({ "agentId": "a", "turnId": " " })), "turnId is required.");
        assert_eq!(parse_interrupt(&json!({ "agentId": "a", "turnId": "t" })).unwrap(), ("a".into(), "t".into()));
    }

    #[test]
    fn the_send_and_stop_keys_are_the_ones_of_electron() {
        // `user-send:` + sha256 of `JSON.stringify([sender?.id ?? null, agentId, clientMessageId])`.
        let key = user_send_key(None, "a", "c");
        assert_eq!(key, format!("user-send:{}", codebot_runtime::thread_lifecycle::ctx::sha256_hex(r#"[null,"a","c"]"#)));
        let member = json!({ "id": "m" });
        assert_ne!(user_send_key(Some(&member), "a", "c"), key);
        assert_eq!(stop_key("a", Some("t")), "a\u{0}t");
        assert_eq!(stop_key("a", None), "a");
    }

    #[test]
    fn the_browser_bar_deliveries_keep_the_newest_ones() {
        let delivery = Delivery::default();
        let ids: Vec<String> = (0..=FROM_CHROME_LIMIT).map(|n| format!("d{n}")).collect();
        delivery.note_from_chrome(&ids);
        assert!(!delivery.from_chrome("d0"));
        assert!(delivery.from_chrome("d1") && delivery.from_chrome(&format!("d{FROM_CHROME_LIMIT}")));
    }
}
