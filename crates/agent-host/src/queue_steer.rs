//! `AgentService.steerQueuedMessage` and its channel `agent:steer-queued-message` (`src/backend/agent-service.ts`,
//! `QueueControls.steer` of `src/backend/agent/queue-controls.ts`, the `local` branch of
//! `src/main/ipc/agent-handlers.ts`).
//!
//! The algorithm is the runtime's ([`codebot_runtime::queue_controls::steer`], replayed against the real class in
//! `crates/runtime/tests/queue_steer.rs`). Here are its ports on the host ([`HostQueuePorts`] implements
//! [`SteerPorts`]) and the `turn/steer` request, which is awaited between the two halves of the algorithm
//! (`steer_prepare`, `steer_finish`) so the agent thread keeps answering other work while the provider answers.
//!
//! The ports that the drain scheduler also asks (`tasks.taskReport`, `mailbox.*`, `deliveryContent.deliveryPromptInput`,
//! `hooks.*`, `providers.configRevision`) are answered by the same `drain` port answers as the delivery start, so a
//! steered message reads the same sources as a started one.
//!
//! Owner: AGENT-ROWS-2.
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::mailbox::queue_controls::HostQueuePorts;
use crate::mailbox::sync;
use crate::request::{IDENTIFIER_LIMIT, object, require_string, scoped_payload};
use codebot_bridge::server::Registry;
use codebot_runtime::conversation_runtime::Target;
use codebot_runtime::host_ports::HostCall;
use codebot_runtime::queue_controls::steer::{SteerFailure, SteerPorts, steer_finish, steer_prepare};
use serde_json::{Value, json};
use std::sync::Arc;

pub const STEER_QUEUED_MESSAGE: &str = "agent:steer-queued-message";
pub const METHODS: &[&str] = &[STEER_QUEUED_MESSAGE];

const DRAIN_SCOPE: &str = "drain";

/// `parseSteerQueuedMessage`: `{ agentId, deliveryId, expectedTurnId }`.
pub fn parse_steer_queued_message(value: &Value) -> AgentResult<Value> {
    let Some(record) = object(value) else {
        return Err(AgentError::invalid("Invalid queued steer request."));
    };
    Ok(json!({
        "agentId": require_string(record.get("agentId"), "agentId", IDENTIFIER_LIMIT)?,
        "deliveryId": require_string(record.get("deliveryId"), "deliveryId", IDENTIFIER_LIMIT)?,
        "expectedTurnId": require_string(record.get("expectedTurnId"), "expectedTurnId", IDENTIFIER_LIMIT)?,
    }))
}

/// `steerQueuedMessage(input)`: a failure is the cause's message (`runCauseEffect`).
pub async fn steer_queued_message(host: &Arc<AgentHost>, input: &Value) -> AgentResult<()> {
    steer(host, input, false).await.map_err(|failure| AgentError::new(failure.message))
}

/// `QueueControls.steer(input, busyModeSteer)`. The chat shows a message that the provider refuses as waiting again
/// (the old app left it in the running turn until the next change of the chat).
pub async fn steer(host: &Arc<AgentHost>, input: &Value, busy_mode_steer: bool) -> Result<(), SteerFailure> {
    if crate::access_end::holds_delivery(host, input["deliveryId"].as_str().unwrap_or_default()) {
        return Err(failure(crate::texts::text("error.project.chatNotShared")));
    }
    let mut ports = HostQueuePorts::new(host);
    // `hooks.taskThreadId` throws for a delivery whose task is gone, after the agent and its client are checked.
    let agent_id = input["agentId"].as_str().unwrap_or_default();
    let delivery_id = input["deliveryId"].as_str().unwrap_or_default();
    let agent = ports.store_existing(agent_id).map_err(failure)?;
    ports.require_ready_client(&agent).map_err(failure)?;
    if crate::threads::tasks::delivery_task_gone(host, delivery_id).map_err(|error| failure(error.message))? {
        return Err(failure(crate::texts::text("error.backend.threadNotFound")));
    }
    let mut prepared = steer_prepare(&mut ports, input, busy_mode_steer)?;
    let plans = prepared.client["provider"] == "claude" && crate::plan_mode::is_marked(host, delivery_id);
    if plans {
        prepared.params["permissionMode"] = json!("plan");
    }
    let response = send(host, &prepared.client, &prepared.params).await;
    if plans && response.is_ok() {
        crate::plan_mode::turn_joined(host, agent_id, input["expectedTurnId"].as_str().unwrap_or_default());
    }
    let finished = steer_finish(&mut ports, prepared, response);
    if finished.is_err() {
        let thread = ports.task_thread_id(delivery_id);
        ports.emit_snapshot(agent_id, thread.as_deref(), None, None);
    }
    finished
}

fn failure(message: String) -> SteerFailure {
    SteerFailure { message, unsupported: false }
}

/// `client.request("turn/steer", params, decodeRecordResponse)`.
async fn send(host: &Arc<AgentHost>, client: &Value, params: &Value) -> Result<Value, String> {
    let name = client["name"].as_str().unwrap_or_default();
    let provider = client["provider"].as_str().unwrap_or_default();
    let shared = host.ports().client_of_id(name).ok_or_else(|| format!("The {provider} provider stopped."))?;
    let runtime = host.providers().runtime_client(&shared).ok_or_else(|| format!("The {provider} provider stopped."))?;
    let response = runtime.request("turn/steer", params.clone(), None).await.map_err(|failure| failure.message())?;
    if response.is_object() { Ok(response) } else { Err(format!("The {provider} provider answered turn/steer with no record.")) }
}

/// `agentProviderDescriptor(provider).steer` of the providers that are not `native`.
const DEFERRED: &[&str] = &["cursor", "cline", "kimi", "copilot", "mistral", "hermes"];
const REPORTED: &[&str] = &["opencode", "acp"];
const NATIVE: &[&str] =
    &["codex", "claude", "grok", "antigravity", "devin", "pi", "muse", "inception", "deepseek", "openrouter"];

/// `CUSTOM_AGENT_ID_PATTERN` and the ids reserved at release (`isCustomAgentId`).
fn is_custom_agent_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    let shaped = !bytes.is_empty()
        && bytes.len() <= 40
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-');
    shaped && !["codex", "claude", "grok", "opencode", "antigravity", "acp", "custom"].contains(&id)
}

/// `customAgentIdOfModel(model)`.
fn custom_agent_id_of_model(model: &str) -> Option<&str> {
    let slash = model.find('/').filter(|slash| *slash > 0)?;
    Some(&model[..slash]).filter(|id| is_custom_agent_id(id))
}

/// `agentSteersTurns({ provider, model }, models)` (`packages/contracts/src/agent-providers.ts`).
pub fn agent_steers_turns(provider: &str, model: &str, models: &[Value]) -> bool {
    let known = NATIVE.contains(&provider) || DEFERRED.contains(&provider) || REPORTED.contains(&provider);
    if !known || !REPORTED.contains(&provider) {
        return !known || NATIVE.contains(&provider);
    }
    let steers = |entry: &Value| entry["provider"] == provider && entry["steersTurns"] == true;
    if provider != "acp" {
        return models.iter().any(steers);
    }
    let agent_id = custom_agent_id_of_model(model);
    models.iter().any(|entry| {
        steers(entry)
            && match agent_id {
                None => entry["id"].as_str() == Some(model),
                Some(id) => entry["id"].as_str().and_then(custom_agent_id_of_model) == Some(id),
            }
    })
}

fn target(host: &Arc<AgentHost>, agent_id: &str, thread_id: Option<&str>) -> Target {
    let Some(thread) = thread_id else { return Target::Agent(agent_id.to_string()) };
    let execution = host
        .conversation()
        .with(host, |runtime| {
            let public = runtime.registry.public_thread_for(thread).unwrap_or(thread).to_string();
            runtime.cache().has_execution(&public).then_some(public)
        })
        .ok()
        .flatten();
    execution.map_or_else(|| Target::Agent(agent_id.to_string()), Target::Execution)
}

fn port(host: &Arc<AgentHost>, name: &str, args: Vec<Value>) -> Result<Value, String> {
    host.ports().handle(&HostCall::new(DRAIN_SCOPE, None, name, args))
}

/// A port of the drain scheduler that reads true or false (a failed read is false, logged).
fn flag(host: &Arc<AgentHost>, name: &str, args: Vec<Value>) -> bool {
    port(host, name, args).map(|value| value == json!(true)).unwrap_or_else(|error| {
        tracing::warn!(name, error, "A steer port failed.");
        false
    })
}

fn read(host: &Arc<AgentHost>, name: &str, args: Vec<Value>) -> Value {
    port(host, name, args).unwrap_or_else(|error| {
        tracing::warn!(name, error, "A steer port failed.");
        Value::Null
    })
}

fn own_task(context: &Value) -> bool {
    let delivery = &context["delivery"];
    delivery["sender"]["kind"] == "agent" && delivery["sender"].get("agentId") == delivery.get("recipientAgentId")
}

impl SteerPorts for HostQueuePorts<'_> {
    fn store_existing(&mut self, agent_id: &str) -> Result<Value, String> {
        self.host.store().and_then(|store| store.existing(agent_id)).map(Value::Object).map_err(|error| error.message)
    }

    fn require_ready_client(&mut self, agent: &Value) -> Result<Value, String> {
        let shared = self.host.providers().require_ready_client_for_agent(agent).map_err(|error| error.message())?;
        let provider = crate::providers::runtime::provider_for_agent(agent);
        Ok(json!({ "name": self.host.ports().client_id(&shared), "provider": provider }))
    }

    fn task_thread_id(&mut self, delivery_id: &str) -> Option<String> {
        crate::threads::tasks::thread_for_delivery(self.host, delivery_id).ok().flatten()
    }

    fn routine_session(&mut self, agent_id: &str, public_thread_id: &str) -> Option<String> {
        self.host.conversation().with(self.host, |runtime| runtime.registry.routine_session(agent_id, public_thread_id)).ok().flatten()
    }

    fn task_session(&mut self, task_thread_id: &str, provider: &str) -> Option<String> {
        let store = self.host.store().ok()?;
        let session = store.database().with(|db| codebot_db::thread_misc::ProviderSessions::new(db).active(task_thread_id, provider)).ok()??;
        session["externalSessionId"].as_str().map(str::to_string)
    }

    fn agent_session(&mut self, agent_id: &str) -> Option<String> {
        let session = self.host.store().ok()?.active_provider_session(agent_id).ok()??;
        session["externalSessionId"].as_str().map(str::to_string)
    }

    fn ensure_snapshot(&mut self, agent_id: &str, thread_id: Option<&str>) -> Value {
        match self.host.conversation().with(self.host, |runtime| runtime.ensure_snapshot(agent_id, thread_id)) {
            Ok(Ok(snapshot)) => snapshot,
            Ok(Err(error)) | Err(error) => {
                tracing::warn!(%error, agent_id, "The steer could not read the chat.");
                json!({})
            }
        }
    }

    fn model_for_turn(&mut self, agent_id: &str, turn_id: &str) -> Option<String> {
        crate::engine_routes::drain::model_for_turn(self.host, agent_id, turn_id).ok().flatten()
    }

    fn config_revision(&mut self, client: &Value) -> Value {
        read(self.host, "providers.configRevision", vec![json!({ "$client": client["name"] })])
    }

    fn serves_client(&mut self, model: &str, provider: &str, revision: &Value) -> bool {
        flag(self.host, "hooks.servesModel", vec![json!(model), json!(provider), revision.clone()])
    }

    fn mark_steer_fallback(&mut self, delivery_id: &str, reason: &str) -> Result<(), String> {
        self.host.mailbox().with(|m| m.mark_steer_fallback(delivery_id, reason)).map_err(|error| error.message)
    }

    fn endpoints_available(&mut self) -> Value {
        Value::Array(crate::status::list_models(self.host))
    }

    fn agent_steers_turns(&mut self, runtime: &Value, models: &Value) -> bool {
        let list = models.as_array().map(Vec::as_slice).unwrap_or_default();
        agent_steers_turns(runtime["provider"].as_str().unwrap_or_default(), runtime["model"].as_str().unwrap_or_default(), list)
    }

    fn mark_steering(&mut self, delivery_id: &str, turn_id: &str) -> Result<(), String> {
        self.host.mailbox().with(|m| m.mark_steering(delivery_id, turn_id)).map_err(|error| error.message)
    }

    fn run_for_delivery(&mut self, delivery_id: &str) -> Value {
        read(self.host, "routines.runForDelivery", vec![json!(delivery_id)])
    }

    fn find_deliveries_by_turn(&mut self, agent_id: &str, turn_id: &str) -> Vec<Value> {
        self.host.mailbox().with(|m| m.find_deliveries_by_turn(agent_id, turn_id)).unwrap_or_default()
    }

    fn has_own_reply_from(&mut self, request_id: &str) -> bool {
        self.host.mailbox().with(|m| m.has_own_reply_from(request_id))
    }

    fn store_list(&mut self) -> Vec<Value> {
        self.host.store().map(|store| store.list().into_iter().map(Value::Object).collect()).unwrap_or_default()
    }

    fn linked_run_for_delivery(&mut self, delivery_id: &str) -> Value {
        read(self.host, "routines.linkedRunForDelivery", vec![json!(delivery_id)])
    }

    fn skipped_before(&mut self, run: &Value) -> Value {
        read(self.host, "routines.skippedBefore", vec![run.clone()])
    }

    fn workflow_run_source(&mut self, delivery_id: &str) -> Value {
        read(self.host, "routines.workflowRunSource", vec![json!(delivery_id)])
    }

    fn woken_waits(&mut self, delivery_id: &str) -> Value {
        Value::Array(read(self.host, "routines.wokenWaits", vec![json!(delivery_id)]).as_array().cloned().unwrap_or_default())
    }

    fn continues_wait(&mut self, delivery_id: &str) -> bool {
        flag(self.host, "routines.continuesWait", vec![json!(delivery_id)])
    }

    fn timezone_for_delivery(&mut self, delivery_id: &str) -> Value {
        read(self.host, "routines.timezoneForDelivery", vec![json!(delivery_id)])
    }

    /// `drain.answeredRoutine(delivery)`.
    fn answered_routine(&mut self, delivery: &Value) -> Value {
        let reply = delivery["replyToMessageId"].as_str().filter(|reply| !reply.is_empty());
        let (true, Some(reply)) = (delivery["sender"]["kind"] == "agent", reply) else { return Value::Null };
        let run = read(self.host, "mailbox.routineDeliveryOfRequest", vec![delivery["recipientAgentId"].clone(), json!(reply)]);
        if run["delivery"]["sender"]["kind"] != "routine" {
            return Value::Null;
        }
        let id = json!(run["delivery"]["id"]);
        let task = read(self.host, "mailbox.taskIdForDelivery", vec![id.clone()]);
        let own_session = if !task.is_null() {
            flag(self.host, "tasks.isRoutineThread", vec![task])
        } else {
            !flag(self.host, "channels.store.assignmentForDelivery", vec![id.clone()]) && !flag(self.host, "messaging.ownsDelivery", vec![id])
        };
        if !own_session {
            return Value::Null;
        }
        json!({ "routineName": run["delivery"]["sender"]["routineName"], "task": run["delivery"]["text"] })
    }

    fn follows_up_own_answer(&mut self, delivery: &Value) -> bool {
        self.host.mailbox().with(|m| m.follows_up_own_answer(delivery))
    }

    fn task_report(&mut self, context: &Value) -> Value {
        match context["senderTaskId"].as_str().filter(|task| !task.is_empty()) {
            Some(task) if own_task(context) => read(self.host, "tasks.taskReport", vec![json!(task)]),
            _ => Value::Null,
        }
    }

    /// `drain.taskReportWaiting(context)`: the agents whose requests the task still waits for.
    fn task_report_waiting(&mut self, context: &Value) -> Value {
        let delivery = &context["delivery"];
        let Some(task) = context["senderTaskId"].as_str().filter(|task| !task.is_empty()) else { return json!([]) };
        if !own_task(context) {
            return json!([]);
        }
        let host = self.host;
        let recipient = delivery["recipientAgentId"].clone();
        let arguments = || vec![recipient.clone(), json!(task)];
        if ["mailbox.taskBusy", "mailbox.taskRunsInProvider", "mailbox.taskAwaitsTeammate"].iter().any(|name| flag(host, name, arguments())) {
            return json!([]);
        }
        let mut waiting: Vec<String> = Vec::new();
        let held = read(host, "mailbox.heldRequestIdsOf", vec![delivery["messageId"].clone()]);
        for request in held.as_array().cloned().unwrap_or_default() {
            if flag(host, "mailbox.hasReplyFrom", vec![recipient.clone(), request.clone()])
                || flag(host, "mailbox.heldByTask", vec![recipient.clone(), request.clone(), json!([task])])
            {
                continue;
            }
            if let Some(sender) = read(host, "mailbox.requestSenderAgentId", vec![request]).as_str()
                && !waiting.iter().any(|known| known == sender)
            {
                waiting.push(sender.to_string());
            }
        }
        json!(waiting)
    }

    fn tag_references(&mut self, agent_id: &str, thread_id: Option<&str>) -> Value {
        read(self.host, "hooks.tagReferences", vec![json!(agent_id), json!(thread_id)])
    }

    fn live_voice_relayed(&mut self, delivery_id: &str) -> Value {
        crate::live_voice::live_voice_relayed(self.host, delivery_id).unwrap_or(Value::Null)
    }

    fn comes_from_chrome(&mut self, delivery_id: &str) -> bool {
        self.host.delivery().from_chrome(delivery_id)
    }

    fn delivery_prompt_input(&mut self, context: &Value, options: &Value) -> Vec<Value> {
        let input = crate::delivery_ports::delivery_prompt_input(self.host, context, options);
        input.as_array().cloned().unwrap_or_default()
    }

    fn steer_request(&mut self, _client: &Value, _params: &Value) -> Result<Value, String> {
        Err("turn/steer is awaited by the host between steer_prepare and steer_finish".into())
    }

    fn restore_unsteered(&mut self, delivery_id: &str, turn_id: &str) -> Result<(), String> {
        self.host.mailbox().with(|m| m.restore_unsteered(delivery_id, turn_id)).map_err(|error| error.message)
    }

    fn sync_snapshot_mailbox(&mut self, agent_id: &str, thread_id: Option<&str>) {
        let target = target(self.host, agent_id, thread_id);
        if let Err(error) = sync::edit_live(self.host, &target, sync::sync_mailbox_messages) {
            tracing::warn!(error = %error, "The steer could not sync the mailbox messages of the conversation.");
        }
    }

    fn mark_running(&mut self, delivery_id: &str, turn_id: &str) -> Result<(), String> {
        self.host.mailbox().with(|m| m.mark_running(delivery_id, turn_id)).map_err(|error| error.message)
    }

    fn is_execution_thread(&mut self, thread_id: &Value) -> bool {
        let thread = thread_id.as_str();
        self.host.conversation().with(self.host, |runtime| runtime.is_execution_thread(thread)).unwrap_or(false)
    }

    fn prompt_message(&mut self, context: &Value, delivery: &Value) -> Value {
        crate::engine_routes::history_messages::prompt_message(Some(context), delivery)
    }

    fn push_steered_message(&mut self, agent_id: &str, thread_id: Option<&str>, message: &Value) {
        let target = target(self.host, agent_id, thread_id);
        let message = message.clone();
        let pushed = self.host.conversation().with(self.host, |runtime| {
            runtime.edit_snapshot(&target, |live| {
                if let Some(messages) = live["messages"].as_array_mut() {
                    messages.push(message);
                }
            })
        });
        if let Err(error) = pushed {
            tracing::warn!(%error, "The steer could not add the message to the chat.");
        }
    }

    fn sync_delivery_message(&mut self, agent_id: &str, thread_id: Option<&str>, delivery_id: &str) {
        let target = target(self.host, agent_id, thread_id);
        let delivery_id = delivery_id.to_string();
        let edited = sync::edit_live(self.host, &target, move |host, snapshot| sync::sync_delivery_message(host, snapshot, &delivery_id));
        if let Err(error) = edited {
            tracing::warn!(error = %error, "The steer could not sync the delivery message.");
        }
    }

    fn emit_snapshot(&mut self, agent_id: &str, thread_id: Option<&str>, reason: Option<&str>, details: Option<&Value>) {
        let target = target(self.host, agent_id, thread_id);
        let details = details.cloned();
        let emitted = self.host.conversation().with(self.host, |runtime| runtime.emit_conversation(&target, reason, details));
        if let Ok(Err(error)) | Err(error) = emitted {
            tracing::warn!(%error, "The steer could not emit the conversation.");
        }
    }
}

/// Registers the channel.
pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    let steer_host = Arc::clone(host);
    registry.register(STEER_QUEUED_MESSAGE, move |call| {
        let host = Arc::clone(&steer_host);
        async move {
            host.remember(&call);
            let input = parse_steer_queued_message(&scoped_payload(&call.params)?)?;
            host.run(move |host| async move { steer_queued_message(&host, &input).await }).await??;
            Ok(Value::Null)
        }
    });
}
