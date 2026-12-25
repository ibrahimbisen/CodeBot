//! The `threads.*` port contract: [`ThreadLifecycle::call`] runs one method of the TS `ThreadLifecycle` from named
//! parameters (the keys that `tools/record-thread-start.ts` records as `in`), and [`port_params`] names the positional
//! arguments of a host port call (`threads.ensureThread [agent, clientId, executionThreadId]` of the drain scheduler).
//!
//! A client parameter is the client JSON `{$client, provider, turnContext, methods}`, or its id (a string, or
//! `{$client}`) that the sync port `clients.describe [id]` turns into that JSON. A parameter of the wrong shape fails
//! before the first port call. A hold of `holdRuntimeRefresh` is kept under the `handle` of the caller, or under a new
//! handle `{"$hold": n}` that the call returns; `releaseRuntimeRefresh {handle}` runs the release function of that hold.
use super::ThreadLifecycle;
use super::ctx::{Client, Res, failure, resolve_client, truthy};
use crate::redaction::Redactor;
use crate::turn_lifecycle::{TurnError, TurnPorts};
use serde_json::{Map, Value, json};

/// The parameters of each method, in the order of the TS signature (the `held` callback of `releaseIdleSession` is the
/// port `caller.held`, the decoder of `requestWithArchivedThreadRecovery` follows from the method).
const SIGNATURES: &[(&str, &[&str])] = &[
    ("addBackgroundResult", &["agent", "threadId", "text"]),
    ("addRoutineDigest", &["agent", "routineName", "answer", "routineThreadId"]),
    ("applyPendingRuntimeRefresh", &["agent", "startingDeliveryIds"]),
    ("approvalPolicy", &["agent"]),
    ("buildProviderHandoff", &["agentId", "threadId"]),
    ("capturedWorkSteps", &["session"]),
    ("closeRoutineThread", &["externalThreadId", "archive"]),
    ("consumePendingHandoff", &["threadId"]),
    ("deletePendingHandoff", &["threadId", "sent"]),
    ("deleteProviderSessionFiles", &["sessionId", "databaseSessionId"]),
    ("dispose", &[]),
    ("dropRefusedProviderSession", &["agentId", "externalThreadId"]),
    ("endThreadContext", &["threadId"]),
    ("ensureThread", &["agent", "client", "executionThreadId"]),
    ("holdRuntimeRefresh", &["agentId", "sideThread", "handle"]),
    ("leaveThreadContext", &["threadId"]),
    ("loadSessionForCompaction", &["agentId", "client", "externalThreadId"]),
    ("logRecovery", &["agentId", "provider", "outcome"]),
    ("mainContextBusy", &["agent"]),
    ("mainRunsBackgroundWork", &["agent"]),
    ("providerContextBusy", &["agent"]),
    ("readWorkSteps", &["session"]),
    ("reconcileProviderSessionFiles", &[]),
    ("refreshAgentRuntime", &["agentId"]),
    ("refreshAllAgentRuntimes", &["timing"]),
    ("releaseAgentSessions", &["agentId", "recorded"]),
    ("releaseDeletedSession", &["externalThreadId"]),
    ("releaseIdleSession", &["externalThreadId", "client"]),
    ("releaseRuntimeRefresh", &["handle"]),
    ("requestWithArchivedThreadRecovery", &["agent", "client", "method", "params"]),
    ("resumeThread", &["agent", "client", "externalThreadId"]),
    ("retireProviderSession", &["agent", "externalThreadId"]),
    ("rotateProviderSession", &["agentId", "client", "externalThreadId"]),
    ("rotatesSession", &["agentId", "externalThreadId"]),
    ("runtimeRefreshPending", &["agentId"]),
    ("saveWorkSteps", &["session", "captured"]),
    ("setPendingHandoff", &["threadId", "handoff"]),
    ("setPendingRewind", &["threadId", "rewind"]),
    ("startProviderThread", &["agent", "client", "publicThreadId", "reason"]),
    ("startRoutineThread", &["owner", "client", "routineThreadId", "shortPromptCache"]),
    ("threadParams", &["agent", "client", "externalThreadId"]),
];

/// The named parameters of a positional `threads.<method>` call: `None` for a method that the contract does not have.
/// Missing trailing arguments stay missing.
pub fn port_params(method: &str, args: &[Value]) -> Option<Value> {
    let (_, keys) = SIGNATURES.iter().find(|(name, _)| *name == method)?;
    Some(Value::Object(keys.iter().zip(args).map(|(key, value)| ((*key).to_string(), value.clone())).collect::<Map<_, _>>()))
}

/// The methods of the contract.
pub fn port_methods() -> impl Iterator<Item = &'static str> {
    SIGNATURES.iter().map(|(name, _)| *name)
}

/// The key of a hold handle: a string as it is, another value as its JSON text.
fn handle_key(handle: &Value) -> String {
    match handle {
        Value::String(text) => format!("s:{text}"),
        other => format!("j:{other}"),
    }
}

struct Params<'a> {
    method: &'a str,
    values: &'a Value,
}

impl<'a> Params<'a> {
    fn invalid(&self, key: &str) -> TurnError {
        failure("Error", &format!("threads.{}: invalid parameter {key}.", self.method), &[])
    }

    /// A present value (`null` counts as present, as for the TS parameter).
    fn value(&self, key: &str) -> Res<&'a Value> {
        self.values.get(key).ok_or_else(|| self.invalid(key))
    }

    fn record(&self, key: &str) -> Res<&'a Value> {
        self.values.get(key).filter(|v| v.is_object()).ok_or_else(|| self.invalid(key))
    }

    fn string(&self, key: &str) -> Res<&'a str> {
        self.values.get(key).and_then(Value::as_str).ok_or_else(|| self.invalid(key))
    }

    /// An optional string: missing or `null` is the TS `undefined` (the methods test them with `??` or truthiness).
    fn optional_string(&self, key: &str) -> Res<Option<&'a str>> {
        match self.values.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.as_str())),
            Some(_) => Err(self.invalid(key)),
        }
    }

    fn flag(&self, key: &str) -> bool {
        truthy(self.values.get(key))
    }

    fn client(&self, ports: &mut dyn TurnPorts) -> Res<Client> {
        let value = self.values.get("client").ok_or_else(|| self.invalid("client"))?;
        resolve_client(ports, value)?.ok_or_else(|| self.invalid("client"))
    }
}

fn text_or_null(text: Option<String>) -> Value {
    text.map_or(Value::Null, Value::String)
}

impl ThreadLifecycle {
    /// Runs `threads.<method>` with named parameters. The answer is the JSON of the TS result (`undefined` → `null`).
    pub fn call(&mut self, ports: &mut dyn TurnPorts, redactor: &Redactor, method: &str, params: &Value) -> Res<Value> {
        let p = Params { method, values: params };
        if !params.is_object() {
            return Err(failure("Error", &format!("threads.{method}: the parameters must be an object."), &[]));
        }
        match method {
            "addBackgroundResult" => {
                let (agent, thread_id, text) = (p.record("agent")?, p.string("threadId")?, p.string("text")?);
                self.add_background_result(ports, redactor, agent, thread_id, text).map(|()| Value::Null)
            }
            "leaveThreadContext" => self.leave_thread_context(ports, p.string("threadId")?).map(|tasks| json!(tasks)),
            "setPendingRewind" => {
                let rewind = params.get("rewind").filter(|rewind| rewind.is_object()).cloned();
                self.set_pending_rewind(p.string("threadId")?, rewind);
                Ok(Value::Null)
            }
            "addRoutineDigest" => {
                let (agent, name, answer, routine) = (p.record("agent")?, p.string("routineName")?, p.string("answer")?, p.optional_string("routineThreadId")?);
                self.add_routine_digest(ports, redactor, agent, name, answer, routine).map(|()| Value::Null)
            }
            "applyPendingRuntimeRefresh" => {
                let agent = p.record("agent")?;
                let starting = match params.get("startingDeliveryIds") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Array(ids)) => ids.clone(),
                    Some(_) => return Err(p.invalid("startingDeliveryIds")),
                };
                self.apply_pending_runtime_refresh(ports, agent, Some(starting.as_slice())).map(|()| Value::Null)
            }
            "approvalPolicy" => self.approval_policy(ports, p.record("agent")?),
            "buildProviderHandoff" => {
                let (agent_id, thread_id) = (p.string("agentId")?, p.string("threadId")?);
                self.build_provider_handoff(ports, redactor, agent_id, thread_id).map(text_or_null)
            }
            "capturedWorkSteps" => {
                let steps = self.captured_work_steps(ports, p.record("session")?)?;
                Ok(Self::captured_work_steps_json(steps.as_deref()))
            }
            "closeRoutineThread" => {
                let external = p.string("externalThreadId")?;
                self.close_routine_thread(ports, external, p.flag("archive"), p.flag("forgotten")).map(|()| Value::Null)
            }
            "consumePendingHandoff" => Ok(self.consume_pending_handoff(p.string("threadId")?).map_or(Value::Null, |h| json!(h))),
            "deletePendingHandoff" => {
                let (thread_id, sent) = (p.string("threadId")?, p.optional_string("sent")?);
                self.delete_pending_handoff(ports, thread_id, sent).map(|()| Value::Null)
            }
            "deleteProviderSessionFiles" => {
                let (session_id, database_id) = (p.string("sessionId")?, p.optional_string("databaseSessionId")?);
                self.delete_provider_session_files(ports, session_id, database_id).map(|()| Value::Null)
            }
            "dispose" => {
                self.dispose();
                Ok(Value::Null)
            }
            "dropRefusedProviderSession" => {
                let (agent_id, external) = (p.string("agentId")?, p.string("externalThreadId")?);
                self.drop_refused_provider_session(ports, agent_id, external).map(|()| Value::Null)
            }
            "endThreadContext" => self.end_thread_context(ports, p.string("threadId")?).map(|()| Value::Null),
            "ensureThread" => {
                let (agent, execution) = (p.record("agent")?, p.optional_string("executionThreadId")?);
                let client = p.client(ports)?;
                self.ensure_thread(ports, redactor, agent, &client, execution).map(Value::String)
            }
            "holdRuntimeRefresh" => {
                let agent_id = p.string("agentId")?;
                let side = p.flag("sideThread");
                match params.get("handle").filter(|h| !h.is_null()) {
                    Some(handle) => {
                        self.hold_by_handle(handle_key(handle), agent_id, side);
                        Ok(Value::Null)
                    }
                    None => {
                        let handle = self.new_hold_handle();
                        self.hold_by_handle(handle_key(&handle), agent_id, side);
                        Ok(handle)
                    }
                }
            }
            "loadSessionForCompaction" => {
                let (agent_id, external) = (p.string("agentId")?, p.string("externalThreadId")?);
                let client = p.client(ports)?;
                self.load_session_for_compaction(ports, redactor, agent_id, &client, external).map(Value::Bool)
            }
            "logRecovery" => {
                let (agent_id, provider, outcome) = (p.value("agentId")?, p.value("provider")?, p.value("outcome")?);
                self.log_recovery(ports, agent_id, provider, outcome).map(|()| Value::Null)
            }
            "mainContextBusy" => self.main_context_busy(ports, p.record("agent")?).map(Value::Bool),
            "mainRunsBackgroundWork" => self.main_runs_background_work(ports, p.record("agent")?).map(Value::Bool),
            "providerContextBusy" => self.provider_context_busy(ports, p.record("agent")?).map(Value::Bool),
            "readWorkSteps" => self.read_work_steps(ports, p.record("session")?).map(text_or_null),
            "reconcileProviderSessionFiles" => self.reconcile_provider_session_files(ports).map(|()| Value::Null),
            "refreshAgentRuntime" => self.refresh_agent_runtime(ports, p.string("agentId")?).map(|()| Value::Null),
            "refreshAllAgentRuntimes" => self.refresh_all_agent_runtimes(ports, p.string("timing")?).map(|()| Value::Null),
            "releaseAgentSessions" => {
                let agent_id = p.string("agentId")?;
                let rows = p.value("recorded")?.as_array().ok_or_else(|| p.invalid("recorded"))?;
                let mut recorded = Vec::with_capacity(rows.len());
                for row in rows {
                    let external = row.get("externalThreadId").and_then(Value::as_str).ok_or_else(|| p.invalid("recorded"))?;
                    let client = resolve_client(ports, row.get("client").unwrap_or(&Value::Null))?;
                    recorded.push((external.to_string(), client));
                }
                self.release_agent_sessions(ports, agent_id, &recorded).map(|()| Value::Null)
            }
            "releaseDeletedSession" => self.release_deleted_session(ports, p.string("externalThreadId")?).map(|()| Value::Null),
            "releaseIdleSession" => {
                let external = p.string("externalThreadId")?;
                let client = p.client(ports)?;
                self.release_idle_session(ports, external, &client).map(|state| json!(state))
            }
            "releaseRuntimeRefresh" => {
                let handle = p.value("handle")?;
                self.release_by_handle(&handle_key(handle));
                Ok(Value::Null)
            }
            "requestWithArchivedThreadRecovery" => {
                let (agent, request_method, request_params) = (p.record("agent")?, p.string("method")?, p.value("params")?);
                let client = p.client(ports)?;
                self.request_with_archived_thread_recovery(ports, redactor, agent, &client, request_method, request_params)
            }
            "resumeThread" => {
                let (agent, external) = (p.record("agent")?, p.string("externalThreadId")?);
                let client = p.client(ports)?;
                self.resume_thread(ports, redactor, agent, &client, external).map(|()| Value::Null)
            }
            "retireProviderSession" => {
                let (agent, external) = (p.record("agent")?, p.string("externalThreadId")?);
                self.retire_provider_session(ports, agent, external).map(|()| Value::Null)
            }
            "rotateProviderSession" => {
                let (agent_id, external) = (p.string("agentId")?, p.string("externalThreadId")?);
                let client = p.client(ports)?;
                self.rotate_provider_session_with(ports, redactor, agent_id, &client, external).map(text_or_null)
            }
            "rotatesSession" => {
                let (agent_id, external) = (p.string("agentId")?, p.string("externalThreadId")?);
                self.rotates_session(ports, agent_id, external).map(Value::Bool)
            }
            "runtimeRefreshPending" => Ok(Value::Bool(self.runtime_refresh_pending(p.string("agentId")?))),
            "saveWorkSteps" => {
                let (session, captured) = (p.record("session")?, p.string("captured")?);
                self.save_work_steps(ports, session, captured).map(|()| Value::Null)
            }
            "setPendingHandoff" => {
                let (thread_id, handoff) = (p.string("threadId")?, p.string("handoff")?);
                self.set_pending_handoff(thread_id, handoff);
                Ok(Value::Null)
            }
            "startProviderThread" => {
                let (agent, public, reason) = (p.record("agent")?, p.string("publicThreadId")?, p.optional_string("reason")?);
                let client = p.client(ports)?;
                self.start_provider_thread(ports, redactor, agent, &client, public, reason).map(Value::String)
            }
            "startRoutineThread" => {
                let (owner, routine) = (p.record("owner")?, p.optional_string("routineThreadId")?);
                let client = p.client(ports)?;
                let short = p.flag("shortPromptCache");
                self.start_routine_thread(ports, redactor, owner, &client, routine, short).map(Value::String)
            }
            "threadParams" => {
                let (agent, external) = (p.record("agent")?, p.string("externalThreadId")?);
                let client = p.client(ports)?;
                self.thread_params(ports, redactor, agent, &client, external)
            }
            other => Err(failure("Error", &format!("No such method: threads.{other}"), &[])),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positional_arguments_get_their_names() {
        assert_eq!(port_params("ensureThread", &[json!({ "id": "a1" }), json!("c-codex")]), Some(json!({ "agent": { "id": "a1" }, "client": "c-codex" })));
        assert_eq!(port_params("holdRuntimeRefresh", &[json!("a1"), json!(true)]), Some(json!({ "agentId": "a1", "sideThread": true })));
        assert_eq!(port_params("dispose", &[]), Some(json!({})));
        assert_eq!(port_params("nothing", &[]), None);
        let mut names: Vec<&str> = port_methods().collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
    }

    #[test]
    fn handles() {
        assert_ne!(handle_key(&json!("{\"$hold\":1}")), handle_key(&json!({ "$hold": 1 })));
        assert_eq!(handle_key(&json!({ "$hold": 1 })), "j:{\"$hold\":1}");
    }
}
