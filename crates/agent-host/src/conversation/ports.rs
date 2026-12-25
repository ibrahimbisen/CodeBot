//! The `conversation.*` ports of the engines: `ConversationRuntime` of `conversation-runtime.ts` as the TypeScript port
//! server answers it (a path into `deps.conversation`), with the special ports of the turn route
//! (`rust-turn-route.ts`: `conversation.$putSnapshot`, `conversation.$currentSnapshot`,
//! `conversation.emitConversation`, `conversation.publishConversation`) and `conversation.$appendText`, which adds
//! streamed text to the live snapshot itself.
//!
//! - A snapshot argument is already written into its live snapshot when a port runs ([`crate::ports`]); a port that
//!   works on that snapshot uses its place in the cache ([`PortRequest::live_target`]).
//! - A client crosses as `{ "$client", provider, readsHistory }`; the registry of the runtime keeps the client's id.
//! - `undefined` answers are `null`; a `Map` iterator (`activeSnapshots`, `openAgentThreads`) is a list of pairs.
//! - The lists of the working chats (`activeSnapshots`, `workingSnapshot`, `workingTaskSnapshots`,
//!   `workingChannelSnapshots`) carry no messages: the engines ask for them at each lane and read the thread and the turn.
//!
//! Owner: RT-WIRE3.
use crate::host::AgentHost;
use crate::ports::{PortRequest, PortResult, SharedClient, is_snapshot_json};
use codebot_runtime::conversation_runtime::{ConversationRuntime, Target};
use codebot_runtime::turn_lifecycle::TextPiece;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Weak};

use super::HostConversationStore;

type Runtime = ConversationRuntime<HostConversationStore>;

const STOPPED: &str = "The agent service has stopped.";

/// Runs `work` on the conversation runtime of the host.
fn with<R>(host: &Weak<AgentHost>, work: impl FnOnce(&mut Runtime) -> R) -> Result<R, String> {
    let host = host.upgrade().ok_or_else(|| STOPPED.to_string())?;
    host.conversation().with(&host, work)
}

/// A text or `null` argument (`string | null`).
fn optional_text(request: &PortRequest<'_>, index: usize) -> Option<String> {
    request.arg(index).as_str().map(str::to_string)
}

fn text(request: &PortRequest<'_>, index: usize) -> Result<String, String> {
    request.str_arg(index).map(str::to_string)
}

fn option(value: Option<Value>) -> Value {
    value.unwrap_or(Value::Null)
}

/// The cached snapshot at `target`, as it is now.
fn current(runtime: &Runtime, target: &Target) -> Option<Value> {
    match target {
        Target::Agent(id) => runtime.cache().agent_snapshot(id).cloned(),
        Target::Execution(id) => runtime.cache().execution_snapshot(id).cloned(),
    }
}

/// A client of the registry (its id) as an answer.
fn client_answer(request: &mut PortRequest<'_>, id: Option<String>) -> Value {
    let Some(client) = id.and_then(|id| request.ports().client_of_id(&id)) else { return Value::Null };
    encode_client(request, &client)
}

fn encode_client(request: &mut PortRequest<'_>, client: &SharedClient) -> Value {
    let (provider, reads_history) = {
        let guard = client.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.capabilities().provider.clone(), guard.members().read_history)
    };
    request.encode_client(client, &provider, reads_history)
}

/// Registers the `conversation.*` ports in `scope` (the turn loop, the drain scheduler, boot recovery and the thread
/// lifecycle).
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    let answer = |name: &str, handler: fn(&Weak<AgentHost>, &mut PortRequest<'_>) -> PortResult| {
        let host = weak.clone();
        ports.answer(scope, name, move |request| handler(&host, request));
    };

    // ---- the special ports of the turn route ----

    // `$putSnapshot(agentId, threadId, snapshot)`: the argument was written into the live snapshot when it was read.
    answer("conversation.$putSnapshot", |_, _| Ok(Value::Null));
    answer("conversation.$currentSnapshot", |_, request| {
        let agent = text(request, 0)?;
        let thread = optional_text(request, 1);
        Ok(option(request.live_snapshot(&agent, thread.as_deref())?.map(|(_, snapshot)| snapshot)))
    });
    // `$appendText(agentId, threadId, {messageId, text, reasoning, newPart})`: the message that took the text, or null.
    answer("conversation.$appendText", |host, request| {
        let (agent, thread) = (text(request, 0)?, text(request, 1)?);
        let part = request.arg(2).clone();
        let field = |key: &str| part.get(key).and_then(Value::as_str).unwrap_or_default();
        let flag = |key: &str| part.get(key).and_then(Value::as_bool).unwrap_or(false);
        let piece = TextPiece { message_id: field("messageId"), text: field("text"), reasoning: flag("reasoning"), new_part: flag("newPart") };
        let message = with(host, |runtime| runtime.append_text(&agent, &thread, &piece))?;
        Ok(option(message.map(|message| json!({ "commentary": message.commentary, "createdAt": message.created_at }))))
    });
    answer("conversation.emitConversation", |host, request| {
        let copy = request.arg(0).clone();
        if !is_snapshot_json(&copy) {
            return Err("The engine sent conversation.emitConversation without a snapshot.".into());
        }
        let event_type = request.arg(1).as_str().map(str::to_string);
        let detail = if request.arg(2).is_null() {
            let mut detail = Map::new();
            if let Some(active) = copy.get("activeTurnId") {
                detail.insert("activeTurnId".into(), active.clone());
            }
            let count = copy.get("messages").and_then(Value::as_array).map_or(0, Vec::len);
            detail.insert("messageCount".into(), json!(count));
            Value::Object(detail)
        } else {
            request.arg(2).clone()
        };
        let agent = copy.get("agentId").and_then(Value::as_str).unwrap_or_default().to_string();
        let thread = copy.get("threadId").and_then(Value::as_str).map(str::to_string);
        if std::env::var_os("CODEBOT_PORT_TRACE").is_some() {
            let messages = copy.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
            let parts: Vec<String> =
                messages.iter().map(|message| format!("{}/{}/{}", message["author"], message["status"], message["text"])).collect();
            eprintln!("emitConversation {agent} {thread:?} {event_type:?}: [{}]", parts.join(", "));
        }
        let found = request.live_snapshot(&agent, thread.as_deref())?;
        if std::env::var_os("CODEBOT_PORT_TRACE").is_some() {
            let live = found.as_ref().map(|(target, snapshot)| {
                let count = snapshot.get("messages").and_then(Value::as_array).map_or(0, Vec::len);
                format!("{target:?} turn {} messages {count}", snapshot["activeTurnId"])
            });
            eprintln!("emitConversation live: {live:?}");
        }
        match found {
            Some((target, _)) => with(host, |runtime| runtime.emit_conversation(&target, event_type.as_deref(), Some(detail)))??,
            None => {
                let mut detached = copy;
                with(host, |runtime| runtime.emit_detached(&mut detached, event_type.as_deref(), Some(detail)))??;
            }
        }
        Ok(Value::Null)
    });
    answer("conversation.publishConversation", |host, request| {
        let signature = request.arg(1).as_str().map(str::to_string);
        let target = request.live_target(0).cloned();
        let snapshot = request.arg(0).clone();
        with(host, |runtime| -> Result<(), String> {
            match target {
                Some(target) => {
                    let Some(mut live) = current(runtime, &target) else {
                        let mut detached = snapshot;
                        return runtime.publish_conversation(&mut detached, signature.as_deref());
                    };
                    runtime.publish_conversation(&mut live, signature.as_deref())?;
                    runtime.edit_snapshot(&target, |cached| *cached = live);
                    Ok(())
                }
                None => {
                    let mut detached = snapshot;
                    runtime.publish_conversation(&mut detached, signature.as_deref())
                }
            }
        })??;
        Ok(Value::Null)
    });

    // ---- snapshots ----

    answer("conversation.ensureSnapshot", |host, request| {
        let agent = text(request, 0)?;
        let thread = optional_text(request, 1);
        with(host, |runtime| runtime.ensure_snapshot(&agent, thread.as_deref()))?
    });
    answer("conversation.setSnapshot", |host, request| {
        let agent = text(request, 0)?;
        let snapshot = request.arg(1).clone();
        with(host, |runtime| runtime.set_snapshot(&agent, &snapshot))?;
        Ok(Value::Null)
    });
    answer("conversation.snapshotToUpdate", |host, request| {
        let agent = text(request, 0)?;
        Ok(option(with(host, |runtime| runtime.snapshot(&agent))??))
    });
    answer("conversation.snapshotWithTurn", |host, request| {
        let (agent, turn) = (text(request, 0)?, text(request, 1)?);
        Ok(option(with(host, |runtime| runtime.snapshot_with_turn(&agent, &turn))?))
    });
    answer("conversation.loadedSnapshot", |host, request| {
        let agent = text(request, 0)?;
        Ok(option(with(host, |runtime| runtime.loaded_snapshot(&agent).cloned())?))
    });
    answer("conversation.executionSnapshot", |host, request| {
        let thread = text(request, 0)?;
        Ok(option(with(host, |runtime| runtime.execution_snapshot(&thread))??))
    });
    answer("conversation.activeSnapshots", |host, _| {
        let pairs = with(host, |runtime| runtime.active_snapshots())?;
        Ok(Value::Array(pairs.into_iter().map(|(agent, snapshot)| json!([agent, snapshot])).collect()))
    });
    answer("conversation.workingSnapshot", |host, request| {
        let agent = text(request, 0)?;
        Ok(option(with(host, |runtime| runtime.working_snapshot(&agent))?))
    });
    answer("conversation.workingTaskSnapshots", |host, request| {
        let agent = text(request, 0)?;
        Ok(Value::Array(with(host, |runtime| runtime.working_task_snapshots(&agent))?))
    });
    answer("conversation.workingChannelSnapshots", |host, request| {
        let agent = text(request, 0)?;
        Ok(Value::Array(with(host, |runtime| runtime.working_channel_snapshots(&agent))?))
    });
    answer("conversation.emitReplacedMessage", |host, request| {
        let (message, event_type) = (text(request, 1)?, text(request, 2)?);
        match request.live_target(0).cloned() {
            Some(target) => with(host, |runtime| runtime.emit_replaced_message(&target, &message, &event_type))??,
            // A snapshot with no live place: TypeScript emits the object it got.
            None => {
                let mut detached = request.arg(0).clone();
                let detail = Some(json!({ "messageId": message }));
                with(host, |runtime| runtime.emit_detached(&mut detached, Some(&event_type), detail))??;
            }
        }
        Ok(Value::Null)
    });

    // ---- threads ----

    answer("conversation.agentForThread", |host, request| {
        let thread = text(request, 0)?;
        Ok(option(with(host, |runtime| runtime.registry.agent_for_thread(&thread).map(|agent| json!(agent)))?))
    });
    answer("conversation.channelForThread", |host, request| {
        let thread = optional_text(request, 0);
        Ok(option(with(host, |runtime| runtime.channel_for_thread(thread.as_deref()).map(|channel| json!(channel)))?))
    });
    answer("conversation.publicThreadId", |host, request| {
        let (agent, fallback) = (text(request, 0)?, text(request, 1)?);
        Ok(json!(with(host, |runtime| runtime.public_thread_id(&agent, &fallback))?))
    });
    answer("conversation.isExecutionThread", |host, request| {
        let thread = optional_text(request, 0);
        Ok(json!(with(host, |runtime| runtime.is_execution_thread(thread.as_deref()))?))
    });
    answer("conversation.isTaskThread", |host, request| {
        let thread = optional_text(request, 0);
        Ok(json!(with(host, |runtime| runtime.is_task_thread(thread.as_deref()))?))
    });
    answer("conversation.isSideThread", |host, request| {
        let thread = optional_text(request, 0);
        Ok(json!(with(host, |runtime| runtime.is_side_thread(thread.as_deref()))?))
    });
    answer("conversation.isRoutineSession", |host, request| {
        let thread = text(request, 0)?;
        Ok(json!(with(host, |runtime| runtime.registry.is_routine_session(&thread))?))
    });
    answer("conversation.registerTaskThread", |host, request| {
        let (agent, thread) = (text(request, 0)?, text(request, 1)?);
        with(host, |runtime| runtime.register_task_thread(&agent, &thread))??;
        Ok(Value::Null)
    });
    answer("conversation.registerChannelThread", |host, request| {
        let (agent, thread, channel) = (text(request, 0)?, text(request, 1)?, text(request, 2)?);
        with(host, |runtime| runtime.register_channel_thread(&agent, &thread, &channel))??;
        Ok(Value::Null)
    });
    answer("conversation.registerExecutionThread", |host, request| {
        let (agent, thread) = (text(request, 0)?, text(request, 1)?);
        with(host, |runtime| runtime.register_execution_thread(&agent, &thread))??;
        Ok(Value::Null)
    });
    answer("conversation.registerRoutineSession", |host, request| {
        let (agent, thread) = (text(request, 0)?, text(request, 1)?);
        with(host, |runtime| runtime.registry.register_routine_session(&agent, &thread))?;
        Ok(Value::Null)
    });
    answer("conversation.forgetRoutineSession", |host, request| {
        let thread = text(request, 0)?;
        with(host, |runtime| runtime.registry.forget_routine_session(&thread))?;
        Ok(Value::Null)
    });
    answer("conversation.bindThread", |host, request| {
        let (external, agent) = (text(request, 0)?, text(request, 1)?);
        let public = optional_text(request, 2).filter(|public| !public.is_empty());
        with(host, |runtime| runtime.registry.bind_thread(&external, &agent, public.as_deref()))?;
        // `this.threadBound?.(externalThreadId)`, after the registry changed.
        if let Some(host) = host.upgrade() {
            host.conversation().thread_bound(&host, &external);
        }
        Ok(Value::Null)
    });
    answer("conversation.unbindThread", |host, request| {
        let external = text(request, 0)?;
        with(host, |runtime| runtime.registry.unbind_thread(&external))?;
        Ok(Value::Null)
    });
    answer("conversation.markThreadLoaded", |host, request| {
        let external = text(request, 0)?;
        let client = request.client_arg(1)?;
        let id = request.ports().client_id(&client);
        with(host, |runtime| runtime.registry.mark_thread_loaded(&external, &id))?;
        Ok(Value::Null)
    });
    answer("conversation.unloadThread", |host, request| {
        let external = text(request, 0)?;
        with(host, |runtime| runtime.registry.unload_thread(&external))?;
        Ok(Value::Null)
    });
    answer("conversation.loadedClientFor", |host, request| {
        let external = text(request, 0)?;
        let id = with(host, |runtime| runtime.registry.loaded_client_for(&external).map(str::to_string))?;
        Ok(client_answer(request, id))
    });
    answer("conversation.openClientFor", |host, request| {
        let external = text(request, 0)?;
        let id = with(host, |runtime| runtime.registry.open_client_for(&external).map(str::to_string))?;
        Ok(client_answer(request, id))
    });
    answer("conversation.openAgentThreads", |host, request| {
        let agent = text(request, 0)?;
        let open = with(host, |runtime| runtime.registry.open_agent_threads(&agent))?;
        let mut pairs = Vec::new();
        for (external, id) in open {
            // `openClientFor` gives the client object; a client that is gone has no entry, as a dropped object.
            let client = client_answer(request, Some(id));
            if !client.is_null() {
                pairs.push(json!([external, client]));
            }
        }
        Ok(Value::Array(pairs))
    });
}
