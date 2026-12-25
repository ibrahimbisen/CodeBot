//! Starting and resuming provider sessions: `ensureThread`, `startProviderThread` (`#startProviderThread`, the
//! preparation of a new session and its cleanup), `startRoutineThread`, `closeRoutineThread`, `addRoutineDigest`,
//! `resumeThread`, `requestWithArchivedThreadRecovery`, `loadSessionForCompaction` and the tool checks of an existing
//! session (`#hasCurrentSessionTools`, `hasCurrentTools`, the tool manifests).
use super::ctx::{Client, Res, arr, as_failure, effect, error_of, failure, get_record, get_string, gs, is_defect, js_json, missing_file, same_client, sync, text_of, truthy};
use super::decode::{decode_record_response, decode_thread_response, decode_turn_response};
use super::handoff_history::{append_digest, routine_digest, read_handoff_history, render_routine_handoff};
use super::params::{session_name, session_name_prefix};
use super::{HANDOFF_WRITES, PortDatabase, ThreadLifecycle, idle_release};
use crate::provider_errors::{is_archived_thread_error, is_missing_provider_session_error};
use crate::redaction::Redactor;
use crate::turn_lifecycle::{PortError, TurnError, TurnPorts};
use serde_json::{Map, Value, json};

/// `FINISHED_SUBAGENT_TURN_LIMIT`.
const FINISHED_SUBAGENT_TURN_LIMIT: usize = 40;
/// `CONVERSATION_SUBAGENTS_ITEM_TYPE`.
const CONVERSATION_SUBAGENTS_ITEM_TYPE: &str = "subagents";

fn port_error(PortError(text): PortError) -> TurnError {
    TurnError::Port(text)
}

/// `client.request(method, params, decoder)` without a decoder: the raw answer.
pub(super) fn request(ports: &mut dyn TurnPorts, client: &Client, method: &str, params: Value) -> Res<Value> {
    effect(ports, "client.request", &[client.arg(), json!(method), params])
}

/// `decodeToolApprovals(value)`: `[[serverKey, tools]]`, `None` for another shape.
fn decode_tool_approvals(value: &Value) -> Option<Vec<(String, Value)>> {
    let mut approvals = Vec::new();
    for entry in value.as_array()? {
        let pair = entry.as_array()?;
        let key = pair.first()?.as_str()?;
        let tools = pair.get(1).filter(|t| t.is_object())?;
        approvals.push((key.to_string(), tools.clone()));
    }
    Some(approvals)
}

fn approvals_of(value: &Value) -> Vec<(String, Value)> {
    decode_tool_approvals(value).unwrap_or_default()
}

/// The decoded approvals as JSON (`decodeToolApprovals` keeps the first two items of each entry).
fn approvals_json(approvals: &[(String, Value)]) -> Value {
    Value::Array(approvals.iter().map(|(key, tools)| json!([key, tools])).collect())
}

/// What `hasCurrentToolsEffect` reads once and gives every `toolFingerprint` call.
struct SessionTools<'a> {
    agent: &'a Value,
    configs: &'a [Value],
    own: &'a Value,
    runtimes: &'a Value,
    environment: &'a Value,
    proxy: &'a Value,
    instructions_file: &'a Value,
}

/// `approvalRevoked(session, current)`: a tool setting of the session changed, or a new tool needs an approval that
/// the session did not have.
fn approval_revoked(session: &[(String, Value)], current: &[(String, Value)]) -> bool {
    // `new Map(entries)`: a later entry with the same key wins.
    let last = |list: &[(String, Value)], key: &str| list.iter().rev().find(|(k, _)| k == key).map(|(_, tools)| tools.clone());
    let changed = session.iter().any(|(key, tools)| {
        let now = last(current, key);
        tools.as_object().is_some_and(|o| o.iter().any(|(tool, setting)| now.as_ref().and_then(|t| t.get(tool)).map(js_json) != Some(js_json(setting))))
    });
    changed
        || current.iter().any(|(key, tools)| {
            let before = last(session, key);
            tools.as_object().is_some_and(|o| {
                o.iter().any(|(tool, setting)| before.as_ref().and_then(|t| t.get(tool)).is_none() && !(setting.is_object() && setting.get("approval_mode") == Some(&json!("approve"))))
            })
        })
}

impl ThreadLifecycle {
    // ------------------------------------------------------------------ remembered session context

    /// `#rememberTurnContext(client, externalThreadId, key)`.
    fn remember_turn_context(&mut self, client: &Client, external_thread_id: &str, key: String) {
        if client.turn_context {
            self.state().given_turn_context.insert(external_thread_id.to_string(), key);
        }
    }

    /// `#turnContextChanged(client, externalThreadId, current)`.
    fn turn_context_changed(&self, client: &Client, external_thread_id: &str, current: &str) -> bool {
        client.turn_context && self.state().given_turn_context.get(external_thread_id).is_some_and(|given| given != current)
    }

    /// `#rulesChanged(agent, client, externalThreadId, publicThreadId)`.
    fn rules_changed(&self, ports: &mut dyn TurnPorts, redactor: &Redactor, agent: &Value, client: &Client, external_thread_id: &str, public: &str) -> Res<bool> {
        let Some(given) = self.state().given_rules.get(external_thread_id).cloned() else { return Ok(false) };
        Ok(given != self.rules_key(ports, redactor, agent, client, public)?)
    }

    // ------------------------------------------------------------------ ensureThread

    /// `ensureThread(agent, client, executionThreadId?)`: the external id of the agent's session for the thread,
    /// started, resumed or replaced as needed.
    pub fn ensure_thread(&mut self, ports: &mut dyn TurnPorts, redactor: &Redactor, agent: &Value, client: &Client, execution_thread_id: Option<&str>) -> Res<String> {
        let agent_id = agent.get("id").cloned().unwrap_or(Value::Null);
        let public = match execution_thread_id {
            Some(thread) => thread.to_string(),
            None => text_of(Some(&effect(ports, "store.ensureThreadId", std::slice::from_ref(&agent_id))?)),
        };
        if let Some(thread) = execution_thread_id.filter(|t| !t.is_empty()) {
            sync(ports, "conversation.registerExecutionThread", &[agent_id.clone(), json!(thread)])?;
        }
        let (current_agent, session) = (|| -> Res<(Value, Value)> {
            let agents = sync(ports, "store.list", &[])?;
            let current = arr(&agents).iter().find(|a| a.get("id") == Some(&agent_id)).cloned().unwrap_or_else(|| agent.clone());
            let session = sync(ports, "store.database.activeProviderSession", &[json!(public), agent.get("provider").cloned().unwrap_or(Value::Null)])?;
            Ok((current, session))
        })()
        .map_err(as_failure)?;
        if !truthy(Some(&session)) {
            return self.start_provider_thread(ports, redactor, &current_agent, client, &public, None);
        }
        let external = text_of(session.get("externalSessionId"));
        sync(ports, "conversation.bindThread", &[json!(external), agent_id.clone(), json!(public)])?;
        match effect(ports, "fs.readFile", &[json!(self.handoff_path(&external)), json!("utf8")]) {
            Ok(handoff) => {
                self.state().pending_handoffs.insert(external.clone(), text_of(Some(&handoff)));
            }
            Err(e) if is_defect(&e) || !missing_file(&e) => return Err(e),
            Err(_) => {}
        }
        let session_agent = self.session_agent(ports, &current_agent, &public)?;
        if !self.has_current_session_tools(ports, &session_agent, client, &external)? {
            let replacement = self.start_provider_thread(ports, redactor, &current_agent, client, &public, Some("configuration-change"))?;
            self.release_provider_session(ports, &external, Some(client), false)?;
            (|| -> Res<()> {
                self.retire_provider_session(ports, &current_agent, &external)?;
                sync(ports, "hooks.logRecovery", &[current_agent.get("id").cloned().unwrap_or(Value::Null), json!(client.provider), json!("replaced")])?;
                Ok(())
            })()
            .map_err(as_failure)?;
            return Ok(replacement);
        }
        let turn_context = self.turn_context_key(ports, &current_agent, client)?;
        let loaded = sync(ports, "conversation.loadedClientFor", &[json!(external)])?;
        let reload = !same_client(&loaded, client)
            || self.turn_context_changed(client, &external, &turn_context)
            || self.rules_changed(ports, redactor, &current_agent, client, &external, &public)?;
        if reload {
            match self.resume_thread(ports, redactor, &current_agent, client, &external) {
                Ok(()) => {}
                Err(e) if is_defect(&e) || !is_missing_provider_session_error(&error_of(&e), &client.provider) => return Err(e),
                Err(_) => {
                    self.retire_provider_session(ports, &current_agent, &external).map_err(as_failure)?;
                    let replacement = self.start_provider_thread(ports, redactor, &current_agent, client, &public, Some("missing-session"))?;
                    sync(ports, "hooks.logRecovery", &[current_agent.get("id").cloned().unwrap_or(Value::Null), json!(client.provider), json!("replaced")])?;
                    return Ok(replacement);
                }
            }
        }
        sync(ports, "conversation.bindThread", &[json!(external), agent_id, json!(public)])?;
        Ok(external)
    }

    // ------------------------------------------------------------------ new sessions

    /// `startProviderThread(agent, client, publicThreadId, reason?)`: a new provider session, with a runtime-refresh hold
    /// while it starts.
    pub fn start_provider_thread(&mut self, ports: &mut dyn TurnPorts, redactor: &Redactor, agent: &Value, client: &Client, public: &str, reason: Option<&str>) -> Res<String> {
        let side = truthy(Some(&sync(ports, "conversation.isSideThread", &[json!(public)])?));
        self.with_runtime_refresh_hold(&text_of(agent.get("id")), side, |lifecycle| lifecycle.prepare_provider_thread(ports, redactor, agent, client, public, reason))
    }

    /// `#startProviderThread(owner, client, publicThreadId, reason?)`.
    fn prepare_provider_thread(&mut self, ports: &mut dyn TurnPorts, redactor: &Redactor, owner: &Value, client: &Client, public: &str, reason: Option<&str>) -> Res<String> {
        let given_context = self.turn_context_key(ports, owner, client)?;
        let rules = self.rules_key(ports, redactor, owner, client, public)?;
        let start = self.start_params(ports, redactor, owner, client, public, false)?;
        let mcp_set = self.mcp_set_fingerprint(ports, &start.mcp_servers, &start.tool_runtimes)?;
        let mut params = start.params.clone();
        params.insert("ephemeral".into(), json!(false));
        let started = self.start_or_fork(ports, client, public, params)?;
        let sessions = sync(ports, "store.database.listProviderSessions", &[json!(public)])?;
        let sessions = arr(&sessions);
        let start_reason = match reason {
            Some(reason) => reason,
            None => match sessions.last() {
                Some(previous) if gs(previous, "provider") == Some(client.provider.as_str()) => "retired-session",
                Some(_) => "provider-switch",
                None => "new-session",
            },
        };
        let replaced = if start_reason == "missing-session" { None } else { sessions.iter().rev().find(|one| gs(one, "provider") == Some(client.provider.as_str())).cloned() };
        let external = text_of(started.thread.get("id"));
        let agent = &start.agent;
        let mut told_digests = 0;
        let prepared = (|| -> Res<()> {
            if client.provider == "codex" {
                let approvals = Self::tool_approvals(&start.mcp_servers, &start.own);
                let fingerprint = self.tool_fingerprint(ports, agent, &start.mcp_servers, &start.own, &approvals, &start.tool_runtimes, &start.environment, &start.proxy, &start.instructions_file, None)?;
                self.write_tool_manifest(ports, &external, &fingerprint, &approvals)?;
            } else if client.has("mcpToolsFixedAtStart") && truthy(Some(&sync(ports, "client.mcpToolsFixedAtStart", &[client.arg(), json!(external)])?)) {
                self.write_tool_manifest(ports, &external, &mcp_set, &json!([]))?;
            }
            let handoff = if started.forked { None } else { self.build_provider_handoff(ports, redactor, &text_of(agent.get("id")), public).map_err(as_failure)? };
            let (handoff, told) = self.rewind_handoff_of(public, handoff, started.forked);
            told_digests = told;
            if let Some(handoff) = handoff.filter(|h| !h.is_empty()) {
                effect(ports, "fs.mkdir", &[json!(self.handoff_directory()), json!({ "recursive": true, "mode": 0o700 })])?;
                effect(ports, "fs.writeFile", &[json!(self.handoff_path(&external)), json!(handoff), json!({ "mode": 0o600 })])?;
                self.state().pending_handoffs.insert(external.clone(), handoff);
            }
            (|| -> Res<()> {
                if agent.get("threadId") == Some(&json!(public)) {
                    sync(ports, "store.bindProviderSession", &[agent.get("id").cloned().unwrap_or(Value::Null), json!(client.provider), json!(external)])?;
                } else {
                    let mut binding = Map::new();
                    binding.insert("threadId".into(), json!(public));
                    binding.insert("provider".into(), json!(client.provider));
                    binding.insert("externalSessionId".into(), json!(external));
                    if let Some(model) = agent.get("model") {
                        binding.insert("model".into(), model.clone());
                    }
                    if let Some(effort) = agent.get("reasoningEffort") {
                        binding.insert("effort".into(), effort.clone());
                    }
                    sync(ports, "store.database.bindProviderSession", &[Value::Object(binding)])?;
                }
                Ok(())
            })()
            .map_err(as_failure)
        })();
        if let Err(e) = prepared {
            if is_defect(&e) {
                return Err(e);
            }
            return match self.delete_provider_session_files(ports, &external, None) {
                Ok(()) => Err(e),
                Err(cleanup) if is_defect(&cleanup) => Err(cleanup),
                Err(_) => Err(failure("AggregateError", "Failed to prepare and clean up the provider session.", &[])),
            };
        }
        self.remember_turn_context(client, &external, given_context);
        self.state().given_rules.insert(external.clone(), rules);
        let agent_id = agent.get("id").cloned().unwrap_or(Value::Null);
        sync(ports, "conversation.bindThread", &[json!(external), agent_id.clone(), json!(public)])?;
        sync(ports, "conversation.markThreadLoaded", &[json!(external), client.arg()])?;
        sync(ports, "conversation.ensureSnapshot", &[agent_id, json!(public)])?;
        self.finish_rewind(ports, public, &external, told_digests)?;
        self.name_session(ports, client, &external, agent, None)?;
        self.retry_archives(ports, client)?;
        if let Some(replaced) = replaced {
            self.archive_session(ports, client, &text_of(replaced.get("externalSessionId")))?;
        }
        Ok(external)
    }

    /// `#nameSession(client, externalThreadId, agent, currentName)`: a failure is only logged.
    fn name_session(&mut self, ports: &mut dyn TurnPorts, client: &Client, external_thread_id: &str, agent: &Value, current_name: Option<&str>) -> Res<()> {
        let name = session_name(agent);
        if !client.has("nameThread") || current_name == Some(name.as_str()) {
            return Ok(());
        }
        if current_name.is_some_and(|current| !current.starts_with(session_name_prefix())) {
            return Ok(());
        }
        match effect(ports, "client.nameThread", &[client.arg(), json!(external_thread_id), json!(name)]) {
            Err(e) if is_defect(&e) => Err(e),
            _ => Ok(()),
        }
    }

    /// `#writeToolManifest(sessionId, fingerprint, approvals)`.
    fn write_tool_manifest(&self, ports: &mut dyn TurnPorts, session_id: &str, fingerprint: &str, approvals: &Value) -> Res<()> {
        effect(ports, "fs.mkdir", &[json!(self.tool_manifest_directory()), json!({ "recursive": true, "mode": 0o700 })])?;
        effect(ports, "fs.writeFile", &[json!(self.tool_manifest_path(session_id)), json!(format!("{fingerprint}\n{}", js_json(approvals))), json!({ "mode": 0o600 })])?;
        Ok(())
    }

    // ------------------------------------------------------------------ routine sessions

    /// `startRoutineThread(owner, client, routineThreadId?)`: a session for one routine run, with the chat (and the
    /// earlier runs) as its handoff.
    pub fn start_routine_thread(&mut self, ports: &mut dyn TurnPorts, redactor: &Redactor, owner: &Value, client: &Client, routine_thread_id: Option<&str>, short_prompt_cache: bool) -> Res<String> {
        let owner_id = owner.get("id").cloned().unwrap_or(Value::Null);
        let chat_thread = text_of(Some(&effect(ports, "store.ensureThreadId", std::slice::from_ref(&owner_id))?));
        let public = routine_thread_id.map_or_else(|| chat_thread.clone(), str::to_string);
        let id = text_of(Some(&owner_id));
        let handoff = (|| -> Res<Option<String>> {
            let names = Self::agent_names(ports)?;
            let chat = read_handoff_history(redactor, &mut PortDatabase { ports: &mut *ports }, &id, &chat_thread, &names).map_err(port_error)?;
            let earlier = match routine_thread_id.filter(|t| !t.is_empty()) {
                Some(thread) => Some(read_handoff_history(redactor, &mut PortDatabase { ports: &mut *ports }, &id, thread, &names).map_err(port_error)?),
                None => None,
            };
            Ok(render_routine_handoff(redactor, &chat, &names, earlier.as_ref()))
        })()
        .map_err(as_failure)?;
        let start = self.start_params(ports, redactor, owner, client, &public, true)?;
        let mut params = start.params;
        params.insert("ephemeral".into(), json!(false));
        params.insert("persistSession".into(), json!(false));
        if short_prompt_cache {
            params.insert("shortPromptCache".into(), json!(true));
        }
        let response = decode_thread_response(&request(ports, client, "thread/start", Value::Object(params))?)?;
        let external = text_of(response["thread"].get("id"));
        sync(ports, "conversation.bindThread", &[json!(external), owner_id.clone(), json!(public)])?;
        sync(ports, "conversation.markThreadLoaded", &[json!(external), client.arg()])?;
        sync(ports, "conversation.registerRoutineSession", &[owner_id, json!(external)])?;
        if let Some(handoff) = handoff.filter(|h| !h.is_empty()) {
            self.state().pending_handoffs.insert(external.clone(), handoff);
        }
        Ok(external)
    }

    /// `closeRoutineThread(externalThreadId, archive = false)`. With `forgotten` the caller took the thread out of the
    /// routine sessions itself.
    pub fn close_routine_thread(&mut self, ports: &mut dyn TurnPorts, external_thread_id: &str, archive: bool, forgotten: bool) -> Res<()> {
        if !forgotten {
            if !truthy(Some(&sync(ports, "conversation.isRoutineSession", &[json!(external_thread_id)])?)) {
                return Ok(());
            }
            sync(ports, "conversation.forgetRoutineSession", &[json!(external_thread_id)])?;
        }
        let client = Self::open_client_for(ports, external_thread_id)?;
        self.release_provider_session(ports, external_thread_id, client.as_ref(), false)?;
        if archive && let Some(client) = &client {
            self.archive_session(ports, client, external_thread_id)?;
        }
        sync(ports, "conversation.unbindThread", &[json!(external_thread_id)])?;
        sync(ports, "conversation.unloadThread", &[json!(external_thread_id)])?;
        self.state().given_turn_context.remove(external_thread_id);
        effect(ports, "compaction.forgetThread", &[json!(external_thread_id)])?;
        self.state().pending_handoffs.remove(external_thread_id);
        Ok(())
    }

    /// `addRoutineDigest(agent, routineName, answer, routineThreadId?)`: the answer of a routine run goes into the
    /// pending handoff of the agent's chat session and of the routine's own thread.
    pub fn add_routine_digest(&mut self, ports: &mut dyn TurnPorts, redactor: &Redactor, agent: &Value, routine_name: &str, answer: &str, routine_thread_id: Option<&str>) -> Res<()> {
        let provider = agent.get("provider").cloned().unwrap_or(Value::Null);
        let threads = [agent.get("threadId").filter(|t| truthy(Some(*t))).map(|t| text_of(Some(t))), routine_thread_id.filter(|t| !t.is_empty()).map(str::to_string)];
        for thread in threads.into_iter().flatten() {
            self.add_routine_digest_to(ports, redactor, &thread, &provider, routine_name, answer)?;
        }
        Ok(())
    }

    /// `#addRoutineDigestTo(threadId, provider, routineName, answer)`.
    fn add_routine_digest_to(&mut self, ports: &mut dyn TurnPorts, redactor: &Redactor, thread_id: &str, provider: &Value, routine_name: &str, answer: &str) -> Res<()> {
        let session = sync(ports, "store.database.activeProviderSession", &[json!(thread_id), provider.clone()])?;
        if !truthy(Some(&session)) {
            self.keep_digest(thread_id, &routine_digest(redactor, routine_name, answer));
            return Ok(());
        }
        let id = text_of(session.get("externalSessionId"));
        self.change_handoff(ports, id, |existing| append_digest(existing, routine_digest(redactor, routine_name, answer)))
    }

    pub(super) fn change_handoff(&mut self, ports: &mut dyn TurnPorts, id: String, change: impl FnOnce(Option<&str>) -> String) -> Res<()> {
        let _writes = self.enter(ports, HANDOFF_WRITES);
        let mut existing = self.consume_pending_handoff(&id);
        if existing.is_none() {
            match effect(ports, "fs.readFile", &[json!(self.handoff_path(&id)), json!("utf8")]) {
                Ok(text) => existing = Some(text_of(Some(&text))),
                Err(e) if is_defect(&e) || !missing_file(&e) => return Err(e),
                Err(_) => {}
            }
        }
        let handoff = change(existing.as_deref());
        effect(ports, "fs.mkdir", &[json!(self.handoff_directory()), json!({ "recursive": true, "mode": 0o700 })])?;
        effect(ports, "fs.writeFile", &[json!(self.handoff_path(&id)), json!(handoff), json!({ "mode": 0o600 })])?;
        self.state().pending_handoffs.insert(id, handoff);
        Ok(())
    }

    // ------------------------------------------------------------------ resume

    /// `#subagentCardsParam(agent, client, externalThreadId)`: the finished subagent cards of a Claude session.
    fn subagent_cards_param(&self, ports: &mut dyn TurnPorts, agent: &Value, client: &Client, external_thread_id: &str) -> Res<Option<Value>> {
        if client.provider != "claude" {
            return Ok(None);
        }
        let agent_id = agent.get("id").cloned().unwrap_or(Value::Null);
        let thread = Self::public_thread_id(ports, &agent_id, external_thread_id)?;
        let rows = sync(ports, "store.database.readConversationMessagesOfItemType", &[agent_id, json!(thread), json!(CONVERSATION_SUBAGENTS_ITEM_TYPE)])?;
        let rows = arr(&rows);
        let cards: Vec<Value> = rows[rows.len().saturating_sub(FINISHED_SUBAGENT_TURN_LIMIT)..]
            .iter()
            .filter(|row| truthy(row.get("turnId")) && truthy(row.get("subagents")))
            .map(|row| json!({ "turnId": row["turnId"], "subagents": row["subagents"] }))
            .collect();
        Ok(Some(Value::Array(cards)))
    }

    /// `resumeThread(agent, client, externalThreadId)`: loads an existing session with the current parameters. An
    /// archived Codex session is unarchived first.
    pub fn resume_thread(&mut self, ports: &mut dyn TurnPorts, redactor: &Redactor, agent: &Value, client: &Client, external_thread_id: &str) -> Res<()> {
        self.wait_for_section(ports, &idle_release(external_thread_id));
        let agent_id = agent.get("id").cloned().unwrap_or(Value::Null);
        sync(ports, "conversation.bindThread", &[json!(external_thread_id), agent_id.clone()])?;
        let given_context = self.turn_context_key(ports, agent, client)?;
        let public = Self::public_thread_id(ports, &agent_id, external_thread_id)?;
        let rules = self.rules_key(ports, redactor, agent, client, &public)?;
        let mut params = match self.thread_params(ports, redactor, agent, client, external_thread_id)? {
            Value::Object(params) => params,
            _ => Map::new(),
        };
        if let Some(cards) = self.subagent_cards_param(ports, agent, client, external_thread_id)? {
            params.insert("subagentCards".into(), cards);
        }
        let params = Value::Object(params);
        let response = match request(ports, client, "thread/resume", params.clone()).and_then(decode_record_response) {
            Ok(response) => response,
            Err(e) if is_defect(&e) || client.provider != "codex" || !is_archived_thread_error(&error_of(&e)) => return Err(e),
            Err(_) => {
                request(ports, client, "thread/unarchive", json!({ "threadId": external_thread_id })).and_then(decode_record_response)?;
                request(ports, client, "thread/resume", params).and_then(decode_record_response)?
            }
        };
        self.remember_turn_context(client, external_thread_id, given_context);
        self.state().given_rules.insert(external_thread_id.to_string(), rules);
        sync(ports, "conversation.markThreadLoaded", &[json!(external_thread_id), client.arg()])?;
        let name = get_string(get_record(Some(&response), "thread"), "name").map(str::to_string);
        self.name_session(ports, client, external_thread_id, agent, name.as_deref())?;
        self.retry_archives(ports, client)
    }

    /// `requestWithArchivedThreadRecovery(agent, client, method, params, decoder)`: the decoder is `decodeTurnResponse`
    /// for `turn/start` (its only TS caller) and `decodeRecordResponse` otherwise.
    pub fn request_with_archived_thread_recovery(&mut self, ports: &mut dyn TurnPorts, redactor: &Redactor, agent: &Value, client: &Client, method: &str, params: &Value) -> Res<Value> {
        let decode = |value: Value| if method == "turn/start" { decode_turn_response(&value) } else { decode_record_response(value) };
        let e = match request(ports, client, method, params.clone()).and_then(decode) {
            Ok(response) => return Ok(response),
            Err(e) => e,
        };
        if is_defect(&e) || client.provider != "codex" || !is_archived_thread_error(&error_of(&e)) {
            return Err(e);
        }
        let Some(thread_id) = get_string(Some(params), "threadId").filter(|t| !t.is_empty()).map(str::to_string) else { return Err(e) };
        self.resume_thread(ports, redactor, agent, client, &thread_id)?;
        request(ports, client, method, params.clone()).and_then(decode)
    }

    /// `loadSessionForCompaction(agentId, client, externalThreadId)`: whether the Codex session is loaded with its tools
    /// (resumed when needed), so that it can compact.
    pub fn load_session_for_compaction(&mut self, ports: &mut dyn TurnPorts, redactor: &Redactor, agent_id: &str, client: &Client, external_thread_id: &str) -> Res<bool> {
        if client.provider != "codex" || same_client(&sync(ports, "conversation.openClientFor", &[json!(external_thread_id)])?, client) {
            return Ok(true);
        }
        let Some(agent) = Self::agent_of(ports, agent_id)? else { return Ok(false) };
        let public = Self::public_thread_id(ports, &json!(agent_id), external_thread_id)?;
        let session_agent = self.session_agent(ports, &agent, &public)?;
        if !self.has_current_tools(ports, &session_agent, client, external_thread_id)? {
            return Ok(false);
        }
        let side = truthy(Some(&sync(ports, "conversation.isSideThread", &[json!(public)])?));
        let resumed = self.with_runtime_refresh_hold(agent_id, side, |lifecycle| lifecycle.resume_thread(ports, redactor, &agent, client, external_thread_id));
        match resumed {
            Ok(()) => Ok(true),
            Err(e) if !is_defect(&e) && is_missing_provider_session_error(&error_of(&e), &client.provider) => Ok(false),
            Err(e) => Err(e),
        }
    }

    // ------------------------------------------------------------------ the tools of an existing session

    /// `#hasCurrentSessionTools(agent, client, sessionId)`.
    fn has_current_session_tools(&mut self, ports: &mut dyn TurnPorts, agent: &Value, client: &Client, session_id: &str) -> Res<bool> {
        if client.provider == "codex" {
            return self.has_current_tools(ports, agent, client, session_id);
        }
        if !client.has("mcpToolsFixedAtStart") || !truthy(Some(&sync(ports, "client.mcpToolsFixedAtStart", &[client.arg(), json!(session_id)])?)) {
            return Ok(true);
        }
        if same_client(&sync(ports, "conversation.loadedClientFor", &[json!(session_id)])?, client) {
            return Ok(true);
        }
        let fingerprint = (|| -> Res<String> {
            let configs = self.agent_mcp_servers(ports, agent)?;
            let runtimes = self.tool_runtimes(ports)?;
            self.mcp_set_fingerprint(ports, &configs, &runtimes)
        })()
        .map_err(as_failure)?;
        match effect(ports, "fs.readFile", &[json!(self.tool_manifest_path(session_id)), json!("utf8")]) {
            Ok(stored) => return Ok(text_of(Some(&stored)).split('\n').next() == Some(fingerprint.as_str())),
            Err(e) if is_defect(&e) || !missing_file(&e) => return Err(e),
            Err(_) => {}
        }
        self.write_tool_manifest(ports, session_id, &fingerprint, &json!([]))?;
        Ok(true)
    }

    /// `hasCurrentToolsEffect(agent, client, sessionId)`: whether a Codex session has the tools, servers, approvals and
    /// instructions it would get now (its manifest), updating a manifest whose differences do not matter.
    fn has_current_tools(&mut self, ports: &mut dyn TurnPorts, agent: &Value, client: &Client, session_id: &str) -> Res<bool> {
        let stored = match effect(ports, "fs.readFile", &[json!(self.tool_manifest_path(session_id)), json!("utf8")]) {
            Ok(stored) => text_of(Some(&stored)),
            Err(e) if !is_defect(&e) && missing_file(&e) => return Ok(false),
            Err(e) => return Err(e),
        };
        effect(ports, "workspace.checkAgentFolders", std::slice::from_ref(agent))?;
        let configs = self.agent_mcp_servers(ports, agent)?;
        let runtimes = self.tool_runtimes(ports)?;
        let own = self.codex_own_servers(ports, client, &configs, &runtimes)?;
        let proxy = self.proxy_fingerprint(ports, &configs)?;
        let environment = sync(ports, "options.agentEnvironment", &[])?;
        let section = sync(ports, "options.sectionTeammates", &[agent.get("id").cloned().unwrap_or(Value::Null)])?;
        let approvals = Self::tool_approvals(&configs, &own);
        let instructions_file = self.instructions_file(ports, agent, client)?;
        let tools = SessionTools { agent, configs: &configs, own: &own, runtimes: &runtimes, environment: &environment, proxy: &proxy, instructions_file: &instructions_file };
        let newline = stored.find('\n');
        let stored_fingerprint = newline.map_or(stored.as_str(), |at| &stored[..at]);
        let fingerprint = self.session_fingerprint(ports, &tools, &approvals, None).map_err(as_failure)?;
        if stored_fingerprint == fingerprint {
            return Ok(true);
        }
        if truthy(Some(&section)) && self.fingerprint_matches(ports, &tools, stored_fingerprint, &approvals, &[Some(&section)])? {
            self.write_tool_manifest(ports, session_id, &fingerprint, &approvals)?;
            return Ok(true);
        }
        let Some(at) = newline else { return Ok(false) };
        let Some(session_approvals) = serde_json::from_str::<Value>(&stored[at + 1..]).ok().and_then(|v| decode_tool_approvals(&v)) else { return Ok(false) };
        if approval_revoked(&session_approvals, &approvals_of(&approvals)) {
            return Ok(false);
        }
        let sections: Vec<Option<&Value>> = if truthy(Some(&section)) { vec![None, Some(&section)] } else { vec![None] };
        if !self.fingerprint_matches(ports, &tools, stored_fingerprint, &approvals_json(&session_approvals), &sections)? {
            return Ok(false);
        }
        self.write_tool_manifest(ports, session_id, &fingerprint, &approvals)?;
        Ok(true)
    }

    /// `this.toolFingerprint(agent, configs, own, approvals, toolRuntimes, environment, proxy, instructionsFile, legacySection)`.
    fn session_fingerprint(&self, ports: &mut dyn TurnPorts, tools: &SessionTools<'_>, approvals: &Value, legacy_section: Option<&Value>) -> Res<String> {
        self.tool_fingerprint(ports, tools.agent, tools.configs, tools.own, approvals, tools.runtimes, tools.environment, tools.proxy, tools.instructions_file, legacy_section)
    }

    /// `matches(sessionApprovals, sections)`: a `threadStep` over `sections.some(...)`.
    fn fingerprint_matches(&self, ports: &mut dyn TurnPorts, tools: &SessionTools<'_>, stored: &str, approvals: &Value, sections: &[Option<&Value>]) -> Res<bool> {
        for legacy in sections {
            if stored == self.session_fingerprint(ports, tools, approvals, *legacy).map_err(as_failure)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// The approvals as a `Map` (a later entry wins).
    fn approval_map(value: &Value) -> HashMap<String, Value> {
        approvals_of(value).into_iter().collect()
    }

    #[test]
    fn approvals() {
        assert!(decode_tool_approvals(&json!([["a", {}], ["b", { "t": 1 }]])).is_some());
        assert!(decode_tool_approvals(&json!([["a", []]])).is_none());
        assert!(decode_tool_approvals(&json!({})).is_none());
        assert_eq!(approval_map(&json!([["a", { "x": 1 }], ["a", { "y": 2 }]]))["a"], json!({ "y": 2 }));
        let approve = json!({ "approval_mode": "approve" });
        let session = approvals_of(&json!([["s", { "read": approve }]]));
        assert!(!approval_revoked(&session, &session));
        assert!(approval_revoked(&session, &approvals_of(&json!([["s", { "read": { "approval_mode": "prompt" } }]]))));
        assert!(!approval_revoked(&session, &approvals_of(&json!([["s", { "read": approve, "write": approve }]]))));
        assert!(approval_revoked(&session, &approvals_of(&json!([["s", { "read": approve, "write": { "approval_mode": "prompt" } }]]))));
    }
}
