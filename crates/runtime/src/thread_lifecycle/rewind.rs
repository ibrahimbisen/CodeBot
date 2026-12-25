use super::ThreadLifecycle;
use super::ctx::{Client, Res, arr, effect, gs, is_defect, sync, text_of, truthy};
use super::decode::decode_thread_response;
use super::handoff_history::{append_digest, digest_of, rewind_handoff};
use super::start::request;
use crate::redaction::Redactor;
use crate::turn_lifecycle::TurnPorts;
use serde_json::{Map, Value, json};

pub(super) const USE_REWIND_PORT: &str = "store.database.useThreadRewind";

pub(super) struct StartedThread {
    pub thread: Value,
    pub forked: bool,
}

fn started(answer: &Value, forked: bool) -> Res<StartedThread> {
    Ok(StartedThread { thread: decode_thread_response(answer)?["thread"].clone(), forked })
}

fn digests_of(rewind: &Value) -> Vec<String> {
    arr(rewind.get("digests").unwrap_or(&Value::Null)).iter().filter_map(Value::as_str).map(str::to_string).collect()
}

impl ThreadLifecycle {
    pub fn set_pending_rewind(&mut self, thread_id: &str, rewind: Option<Value>) {
        match rewind {
            Some(rewind) => self.state().pending_rewinds.insert(thread_id.to_string(), rewind),
            None => self.state().pending_rewinds.remove(thread_id),
        };
    }

    pub(super) fn start_or_fork(&mut self, ports: &mut dyn TurnPorts, client: &Client, public: &str, mut params: Map<String, Value>) -> Res<StartedThread> {
        let source = self.state().pending_rewinds.get(public).filter(|rewind| gs(rewind, "provider") == Some(client.provider.as_str())).cloned();
        let Some((rewind, source)) = source.and_then(|rewind| gs(&rewind, "source").map(str::to_string).map(|source| (rewind, source))) else {
            return started(&request(ports, client, "thread/start", Value::Object(params))?, false);
        };
        match client.provider.as_str() {
            "claude" => {
                params.insert(
                    "forkFrom".into(),
                    json!({ "threadId": source, "beforeIds": rewind.get("beforeIds"), "allowWhole": rewind.get("allowWhole") }),
                );
                let answer = request(ports, client, "thread/start", Value::Object(params))?;
                started(&answer, answer.get("forked") == Some(&json!(true)))
            }
            "codex" if gs(&rewind, "lastTurnId").is_some() => {
                let mut fork = params.clone();
                fork.insert("threadId".into(), json!(source));
                fork.insert("lastTurnId".into(), rewind.get("lastTurnId").cloned().unwrap_or(Value::Null));
                match request(ports, client, "thread/fork", Value::Object(fork)).and_then(|answer| started(&answer, true)) {
                    Ok(thread) if gs(&thread.thread, "id") != Some(source.as_str()) => Ok(thread),
                    Err(error) if is_defect(&error) => Err(error),
                    _ => started(&request(ports, client, "thread/start", Value::Object(params))?, false),
                }
            }
            _ => started(&request(ports, client, "thread/start", Value::Object(params))?, false),
        }
    }

    /// The handoff, and the number of the kept results that it tells.
    pub(super) fn rewind_handoff_of(&self, public: &str, handoff: Option<String>, forked: bool) -> (Option<String>, usize) {
        let Some(rewind) = self.state().pending_rewinds.get(public).cloned() else { return (handoff, 0) };
        let digests = digests_of(&rewind);
        (rewind_handoff(handoff.as_deref(), forked, rewind.get("helpers") == Some(&json!(true)), &digests), digests.len())
    }

    /// The results that came while the new session started go into its handoff too.
    pub(super) fn finish_rewind(&mut self, ports: &mut dyn TurnPorts, public: &str, external: &str, told: usize) -> Res<()> {
        let Some(rewind) = self.state().pending_rewinds.remove(public) else { return Ok(()) };
        sync(ports, USE_REWIND_PORT, &[rewind.get("rewindId").cloned().unwrap_or(Value::Null)])?;
        for digest in digests_of(&rewind).into_iter().skip(told) {
            self.change_handoff(ports, external.to_string(), |existing| append_digest(existing, digest))?;
        }
        Ok(())
    }

    pub fn leave_thread_context(&mut self, ports: &mut dyn TurnPorts, public: &str) -> Res<i64> {
        let sessions = sync(ports, "store.database.listProviderSessions", &[json!(public)])?;
        let mut kept = 0;
        for session in arr(&sessions) {
            let external = text_of(session.get("externalSessionId"));
            let Some(client) = Self::open_client_for(ports, &external)? else { continue };
            let mut tasks = 0;
            if client.provider == "claude" {
                let answer = request(ports, &client, "codebot/session/detach", json!({ "threadId": external }))?;
                tasks = answer.get("tasks").and_then(Value::as_i64).unwrap_or(0);
            } else {
                self.release_provider_session(ports, &external, Some(&client), true)?;
            }
            self.state().given_turn_context.remove(&external);
            self.state().given_rules.remove(&external);
            self.state().pending_handoffs.remove(&external);
            if tasks == 0 {
                sync(ports, "conversation.unbindThread", &[json!(external)])?;
            }
            sync(ports, "conversation.unloadThread", &[json!(external)])?;
            effect(ports, "compaction.forgetThread", &[json!(external)])?;
            kept += tasks;
        }
        Ok(kept)
    }

    pub(super) fn keep_digest(&mut self, public: &str, digest: &str) -> bool {
        let mut state = self.state();
        let Some(rewind) = state.pending_rewinds.get_mut(public) else { return false };
        match rewind.get_mut("digests").and_then(Value::as_array_mut) {
            Some(digests) => digests.push(json!(digest)),
            None => rewind["digests"] = json!([digest]),
        }
        true
    }

    pub fn add_background_result(&mut self, ports: &mut dyn TurnPorts, redactor: &Redactor, agent: &Value, public: &str, text: &str) -> Res<()> {
        let digest = digest_of(redactor, text);
        if self.keep_digest(public, &digest) {
            return Ok(());
        }
        let session = sync(ports, "store.database.activeProviderSession", &[json!(public), agent.get("provider").cloned().unwrap_or(Value::Null)])?;
        if !truthy(Some(&session)) {
            return Ok(());
        }
        let external = text_of(session.get("externalSessionId"));
        self.change_handoff(ports, external, |existing| append_digest(existing, digest))
    }
}
