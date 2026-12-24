//! The `hooks.*` ports of the turn engine that are the agent service itself (`TurnLifecycleOptions.hooks` of
//! agent-service.ts: 2069): `emit`, `emitFailure`, `emitError`, `emitToolUsage`, `turnStopped`, `steerAgentMessage`,
//! `conversationTurnEnded` and `checkFinish`. The hooks of the other parts are answered by their owners
//! (69bec9a41:docs/rust-migration/status/agent-host.md, "Engine ports of the `turns` scope").
//!
//! Owner: RT-WIRE3.
use crate::host::{AgentHost, FAILURE_EVENT, ReportedError};
use crate::ports::{Answer, PortRequest, error_text};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Weak};

/// The service event of a finished tool call (`this.emit("toolUsage", usage)`).
pub const TOOL_USAGE_EVENT: &str = "toolUsage";

const STOPPED: &str = "The agent service has stopped.";

fn host_of(host: &Weak<AgentHost>) -> Result<Arc<AgentHost>, String> {
    host.upgrade().ok_or_else(|| STOPPED.to_string())
}

/// `String(value)` of JavaScript for a value that crossed as JSON.
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::String(text) => text.clone(),
        Value::Bool(on) => on.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(items) => items
            .iter()
            .map(|item| if item.is_null() { String::new() } else { js_string(item) })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// The `error` argument of `hooks.emitError` as `#emitError` reads it: an `Error` (`{ "$error": text }`), a thrown
/// text, or another value. A missing error (`null`, which the TS route's `adapt` makes `undefined`) is the text
/// `"undefined"`.
pub fn reported_error(value: &Value) -> ReportedError {
    if let Some(text) = error_text(value) {
        return ReportedError::error(text, None);
    }
    match value {
        Value::Null => ReportedError::text("undefined"),
        Value::Object(_) => ReportedError { message: js_string(value), record: Some(value.clone()) },
        other => ReportedError::text(js_string(other)),
    }
}

/// The `hooks.*` ports of the service in `scope`.
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    let answer = |name: &str, handler: fn(&Arc<AgentHost>, &mut PortRequest<'_>) -> Result<Value, String>| {
        let host = weak.clone();
        ports.answer(scope, name, move |request| handler(&host_of(&host)?, request));
    };
    // `conversationTurnEnded: (agentId, sideThreadId, counts, memoryCommitted) => this.#memoryReview.turnEnded(..)`:
    // the lines of saved skills that waited for the turn (`#flush`, GAPS2, `skill_suggestion::flush_held_lines`; only
    // the agent's own chat holds them), then the memory review ([`crate::memory_review`]).
    answer("hooks.conversationTurnEnded", |host, request| {
        let agent_id = request.str_arg(0)?;
        let thread_id = request.arg(1).as_str().map(str::to_string);
        if thread_id.is_none() {
            crate::skill_suggestion::flush_held_lines(host, agent_id);
        }
        let counts = request.arg(2).as_bool().unwrap_or(false);
        let committed = request.arg(3).as_bool().unwrap_or(false);
        crate::memory_review::turn_ended(host, agent_id, thread_id.as_deref(), counts, committed);
        Ok(Value::Null)
    });
    // `turnStopped: (agentId, taskId, turnId) => this.#stoppedTurn(agentId, taskId) === turnId || (taskId === null &&
    // this.#requestedNewChats.has(agentId))`.
    answer("hooks.turnStopped", |host, request| {
        let agent_id = request.str_arg(0)?;
        let task_id = request.arg(1).as_str();
        let turn_id = request.str_arg(2)?;
        let stopped = host.delivery().stopped_turn(host, agent_id, task_id).as_deref() == Some(turn_id);
        Ok(json!(stopped || (task_id.is_none() && crate::engine_routes::limits::new_chat_requested(host, agent_id))))
    });
    // `steerAgentMessage: (recipientAgentId, deliveryId) => this.#steerAgentMessage(..., false)`: the steer runs on the
    // agent thread after the hook answers (`wait: false`), as the tool `send_message` does it with `wait: true`.
    answer("hooks.steerAgentMessage", |host, request| {
        let recipient = request.str_arg(0)?.to_string();
        let delivery_id = request.str_arg(1)?.to_string();
        host.spawn(move |host| async move {
            let env = crate::tools::host_env::HostEnv::detached(&host);
            if let Err(error) = env.steer_message(&recipient, &delivery_id).await {
                tracing::warn!(agent_id = recipient, error = ?error, "A message from an agent was not steered into the running turn.");
            }
            crate::mailbox::sync::emit_queue(&host, &recipient);
        });
        Ok(Value::Null)
    });
    // `emit: (event) => this.#emit(event)`.
    answer("hooks.emit", |host, request| {
        let mut event = request.arg(0).clone();
        if event["type"] == "agents-changed" {
            event["agents"] = crate::lifecycle::list_agents_value(host).map_err(|error| error.message)?;
        }
        host.emit(event);
        Ok(Value::Null)
    });
    // `emitFailure: (failure) => this.emit("failure", failure)`.
    answer("hooks.emitFailure", |host, request| {
        host.services().agent_events().publish(FAILURE_EVENT, &json!([request.arg(0).clone()]));
        Ok(Value::Null)
    });
    // `emitToolUsage: (usage) => this.emit("toolUsage", usage)`.
    answer("hooks.emitToolUsage", |host, request| {
        host.services().agent_events().publish(TOOL_USAGE_EVENT, &json!([request.arg(0).clone()]));
        Ok(Value::Null)
    });
    answer("hooks.recordStepDetail", |host, request| {
        host.step_details().record(request.arg(0))?;
        Ok(Value::Null)
    });
    // `emitError: (code, error, agentId, context, link) => this.#emitError(..)`; `null` after the code is `undefined`.
    answer("hooks.emitError", |host, request| {
        let code = request.str_arg(0)?.to_string();
        let error = reported_error(request.arg(1));
        let agent = request.arg(2).as_str().map(str::to_string);
        let context: Option<Map<String, Value>> = request.arg(3).as_object().cloned();
        let link = request.arg(4).as_str().filter(|link| !link.is_empty()).map(str::to_string);
        host.emit_error(&code, &error, agent.as_deref(), context.as_ref(), link.as_deref());
        Ok(Value::Null)
    });
    // `checkFinish: (agentId, input) => this.#checkFinish(agentId, input)` (only with the finish check on). The turn
    // route runs the checks the engine asks for; this port answers an engine that calls the hook itself.
    let host = weak.clone();
    ports.answer_async(scope, "hooks.checkFinish", move |request| {
        let Some(host) = host.upgrade() else { return Answer::Now(Err(STOPPED.into())) };
        let Some(check) = host.turns().check_finish() else {
            return Answer::Now(Err("The app has no port hooks.checkFinish.".into()));
        };
        let agent = match request.str_arg(0) {
            Ok(agent) => agent.to_string(),
            Err(error) => return Answer::Now(Err(error)),
        };
        let input = request.arg(1).clone();
        Answer::Later(Box::pin(async move { check(host, agent, input).await }))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_argument_reads_as_the_typescript_error_does() {
        let error = reported_error(&json!({ "$error": "boom" }));
        assert_eq!((error.message.as_str(), error.record), ("boom", Some(json!({ "message": "boom" }))));
        assert_eq!(reported_error(&json!("plain")).message, "plain");
        assert_eq!(reported_error(&Value::Null).message, "undefined");
        assert_eq!(reported_error(&json!({ "code": "E1" })).message, "[object Object]");
        assert_eq!(reported_error(&json!([1, null, "x"])).message, "1,,x");
    }
}
