//! The `error` and `warning` notifications of `TurnLifecycle.handleNotification`, provider retries
//! (`#providerRetried`, `#movesToBackupAtCapacity`, `#dropCapacityHandOff`), held provider and compaction failures
//! (`#holdCompactionFailure`, `#armCompactionDeadline`, `#stopCompactionLoop`, `#showFailoverError`,
//! `#showsRefusedCredential`, `#markFailed`, `#mayHoldError`, `#carriesWork`).
use super::causes::{account_link, classify_failure, is_balance_diagnostic, is_cause_code, is_codex_account_settings_failure, is_plan_limit_diagnostic, is_usage_limit_diagnostic};
use super::texts::{is_refused_gemini_token, model_at_capacity, provider_descriptor, provider_name, provider_reset_delay_ms, source_text, user_error_text_is_empty};
use super::util::{gr, gs, some_text};
use super::{HeldError, Res, RunningTurn, SourceInfo, TimerKind, TurnLifecycle, TurnPorts, call, call_bool};
use crate::agent_client::Notification;
use crate::provider_errors::{is_non_actionable_codex_warning, refused_session_failure};
use serde_json::{Map, Value, json};

const RETRY_NOTICE_ATTEMPTS: i64 = 3;
const CAPACITY_CAUSE: &str = "provider_unavailable";
const TEXT_RESET_MARGIN_MS: f64 = 60_000.0;
pub(crate) const FAILOVER_CAUSES: [&str; 11] =
    ["billing", "usage_limit", "provider_unavailable", "rate_limit", "authentication", "network", "timeout", "empty_answer", "model_not_found", "invalid_request", "provider_internal_error"];
pub(crate) const CONTINUE_CAUSES: [&str; 5] = ["authentication", "provider_unavailable", "rate_limit", "network", "timeout"];
const POOL_PASS_OVER_CAUSES: [&str; 4] = ["usage_limit", "provider_unavailable", "authentication", "model_not_found"];
const COMPACTION_RETRY_CAUSES: [&str; 2] = ["network", "timeout"];
const CODEX_SAFETY_BLOCKS: [&str; 2] = ["cyberPolicy", "misalignmentPolicyViolation"];

fn opt(value: Option<&str>) -> Value {
    value.map_or(Value::Null, |v| json!(v))
}

/// `{ code, ...(agentId ? { agentId } : {}), ...context }`.
pub(crate) fn failure_signal(code: &str, agent_id: Option<&str>, context: &Value) -> Value {
    let mut out = Map::new();
    out.insert("code".into(), json!(code));
    if let Some(agent) = agent_id {
        out.insert("agentId".into(), json!(agent));
    }
    for (k, v) in context.as_object().into_iter().flatten() {
        out.insert(k.clone(), v.clone());
    }
    Value::Object(out)
}

impl TurnLifecycle {
    pub(crate) fn turn_model(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str) -> Res<Value> {
        call(ports, "hooks.turnModel", &[json!(agent_id), json!(turn_id)])
    }

    /// `client.request("turn/interrupt", { threadId, turnId })` in a fork whose failure is ignored.
    pub(crate) fn interrupt_quietly(&mut self, ports: &mut dyn TurnPorts, client: &SourceInfo, thread_id: &str, turn_id: &str) -> Res<()> {
        let _ = ports.call("client.request", &[client.arg(), json!("turn/interrupt"), json!({ "threadId": thread_id, "turnId": turn_id })]);
        Ok(())
    }

    /// The `error` and `warning` cases of `handleNotification`.
    pub(crate) fn error_event(&mut self, ports: &mut dyn TurnPorts, notification: &Notification, thread_id: Option<String>, agent_id: Option<String>, source: &SourceInfo) -> Res<()> {
        let params = &notification.params;
        let is_error = notification.method == "error";
        let severity = if is_error { "error" } else { "warning" };
        let error = gr(params, "error");
        let message = gs(params, "message").or_else(|| error.and_then(|e| gs(e, "message"))).unwrap_or("").to_string();
        let reported = gs(params, "causeCode").filter(|c| is_cause_code(c));
        let cause = reported.map_or_else(|| classify_failure(error, &message), str::to_string);
        if !is_error && is_non_actionable_codex_warning(&message) {
            return Ok(());
        }
        let agent_id = agent_id.or_else(|| gs(params, "agentId").filter(|_| !is_error).map(str::to_string));
        let agent = some_text(agent_id.as_deref()).map(str::to_string);
        let thread = some_text(thread_id.as_deref()).map(str::to_string);
        if params.get("willRetry") == Some(&json!(true)) {
            let retried = some_text(gs(params, "turnId"));
            if let (Some(a), Some(t), Some(r)) = (&agent, &thread, retried)
                && call_bool(ports, "compaction.providerRetried", &[json!(a), json!(t), json!(r)])? {
                    return Ok(());
                }
            let details = error.and_then(|e| gs(e, "additionalDetails"));
            let capacity = model_at_capacity(error, details).then(|| details.unwrap_or(&message).to_string());
            return self.provider_retried(ports, agent.as_deref(), thread.as_deref(), gs(params, "turnId"), &source.provider, capacity);
        }
        let error_turn = gs(params, "turnId").map(str::to_string);
        let running = |this: &Self| error_turn.as_deref().is_some_and(|t| this.running_turns.has(t));
        if let (true, "empty_answer", Some(a), Some(t), Some(turn)) = (is_error, cause.as_str(), &agent, &thread, some_text(error_turn.as_deref()))
            && self.quiet_after_no_update(ports, a, t, turn)? {
                self.quiet_empty_answers.insert(turn.to_string());
                return Ok(());
            }
        let account_settings = is_error && source.provider == "codex" && is_codex_account_settings_failure(&message);
        let shown = if account_settings { source_text("error.provider.codexAccountSettingsUnreadable", &[]) } else { message.clone() };
        if is_error && some_text(error_turn.as_deref()).is_some() && running(self) {
            let turn = error_turn.as_deref().unwrap_or("");
            self.turn_errors.set(turn, shown.clone());
            self.turn_causes.set(turn, cause.clone());
            if refused_session_failure(&source.provider, &message, None).is_some() {
                return Ok(());
            }
            let info = error.and_then(|e| gs(e, "codexErrorInfo"));
            if source.provider == "codex" && info.is_some_and(|i| CODEX_SAFETY_BLOCKS.contains(&i)) {
                self.safety_blocked_turns.insert(turn.to_string());
                return Ok(());
            }
        }
        if let (true, "rate_limit", Some(a), Some(turn)) = (is_error, cause.as_str(), &agent, &error_turn)
            && self.running_turns.has(turn) && !self.limited_turns.has(turn) {
                let ready = call(ports, "hooks.backupReadyAt", &[json!(a)])?;
                if let Some(at) = ready.as_f64() {
                    self.limited_turns.set(turn, Some(at));
                }
            }
        let info = error.and_then(|e| gs(e, "codexErrorInfo"));
        let limit_provider = !matches!(source.provider.as_str(), "antigravity" | "cursor" | "opencode" | "kimi") && provider_descriptor(&source.provider).1;
        let usage_limit = info == Some("usageLimitExceeded")
            || (is_usage_limit_diagnostic(&message) && (limit_provider || is_plan_limit_diagnostic(&message)))
            || error_turn.as_deref().is_some_and(|t| self.limited_turns.has(t));
        if usage_limit {
            let plan_limit = is_plan_limit_diagnostic(&message) || (info == Some("usageLimitExceeded") && !is_balance_diagnostic(&message));
            if plan_limit && is_error && some_text(error_turn.as_deref()).is_some() && running(self) {
                let turn = error_turn.as_deref().unwrap_or("");
                let delay = if provider_descriptor(&source.provider).1 { None } else { provider_reset_delay_ms(&message, self.now) };
                let named = delay.map(|d| ((self.now as f64 + d + TEXT_RESET_MARGIN_MS) / 1000.0).ceil());
                let kept = self.limited_turns.get(turn).copied().flatten().or(named);
                self.limited_turns.set(turn, kept);
            }
            let model = match (&agent, some_text(error_turn.as_deref())) {
                (Some(a), Some(t)) => self.turn_model(ports, a, t)?,
                _ => Value::Null,
            };
            let context = json!({ "turnId": opt(error_turn.as_deref()), "provider": source.provider, "model": model, "causeCode": cause, "severity": severity });
            call(ports, "providers.refreshUsageAfterLimit", &[source.arg()])?;
            if let (true, Some(a), Some(turn)) = (is_error, &agent, &error_turn)
                && self.running_turns.has(turn) && !self.limited_turns.has(turn) && self.may_hold_error(ports, a, turn, &cause)? {
                    let mut held = HeldError::new(&message, context);
                    held.quiet = true;
                    held.link = account_link(params);
                    self.failover_turns.set(turn, held);
                    return Ok(());
                }
            let held = plan_limit || error_turn.as_deref().is_some_and(|t| self.limited_turns.has(t));
            let task = match (held, is_error, &agent, &thread) {
                (false, true, Some(a), Some(t)) => self.task_for_thread(ports, a, t)?,
                _ => None,
            };
            if task.is_none() && !held && is_error && agent.is_some() && error_turn.is_some() && running(self) {
                let link = opt(account_link(params).as_deref());
                call(ports, "hooks.emitError", &[json!("agent_error"), json!(message), opt(agent.as_deref()), context, link])?;
                return Ok(());
            }
            call(ports, "hooks.emitFailure", &[failure_signal("agent_error", agent.as_deref(), &context)])?;
            if let Some(task) = task {
                call(ports, "hooks.taskFailed", &[json!(task), json!(message)])?;
            }
            return Ok(());
        }
        let model = match (&agent, some_text(error_turn.as_deref())) {
            (Some(a), Some(t)) => self.turn_model(ports, a, t)?,
            _ => Value::Null,
        };
        let context = json!({ "causeCode": cause, "provider": source.provider, "model": model.clone(), "turnId": opt(error_turn.as_deref()), "severity": severity });
        let link = if is_error { account_link(params) } else { None };
        let running_turn = || error_turn.as_deref();
        if let (true, Some(a), Some(t), Some(turn)) = (is_error, &agent, &thread, running_turn())
            && self.running_turns.has(turn) && self.observed_compactions.get(t).map(String::as_str) == Some(turn) && COMPACTION_RETRY_CAUSES.contains(&cause.as_str()) {
                let fresh = self.running_turns.get(turn).is_some_and(|r| !r.acted);
                let skip = fresh && call_bool(ports, "hooks.mayFailOver", &[json!(a)])?;
                if !skip {
                    self.hold_compaction_failure(turn, context, false, source, None);
                    return Ok(());
                }
            }
        // A refused working folder fails again at each start: the turn ends with the error, it does not continue.
        if let (true, "claude", Some(_), Some(turn), "provider_exited") = (is_error, source.provider.as_str(), &agent, running_turn(), cause.as_str())
            && self.running_turns.has(turn) && !crate::folder_access::is_blocked_folder_text(&message) {
                let held = self.compaction_failures.get(turn).cloned();
                let reason = held.as_ref().map_or_else(|| source_text("error.agent.answerCutOff", &[]), |h| h.message.clone());
                if held.is_none() {
                    let mut failure = HeldError::new(&reason, context);
                    failure.exited = true;
                    self.compaction_failures.set(turn, failure);
                }
                self.turn_errors.set(turn, reason);
                return Ok(());
            }
        let refused_token = is_refused_gemini_token(&source.provider, &message);
        if let (true, Some(a), Some(turn)) = (is_error, &agent, running_turn())
            && self.running_turns.has(turn) && POOL_PASS_OVER_CAUSES.contains(&cause.as_str()) && !refused_token && call_bool(ports, "hooks.poolHasOtherAccount", &[json!(a)])? {
                let held = HeldError::new(&message, context.clone());
                self.mark_failed(ports, a, &model, &held)?;
            }
        if let (true, Some(a), Some(turn)) = (is_error, &agent, running_turn())
            && self.running_turns.has(turn) && FAILOVER_CAUSES.contains(&cause.as_str()) {
                let holds = if cause == "empty_answer" {
                    let compacting = match &thread {
                        Some(t) => call_bool(ports, "compaction.isCompactionTurn", &[json!(t), json!(turn)])?,
                        None => false,
                    };
                    !compacting || refused_token || self.may_hold_error(ports, a, turn, &cause)?
                } else {
                    refused_token || self.may_hold_error(ports, a, turn, &cause)?
                };
                if holds {
                    let mut held = HeldError::new(&shown, context);
                    held.link = link;
                    self.failover_turns.set(turn, held);
                    return Ok(());
                }
            }
        if !is_error && user_error_text_is_empty(&message) {
            call(ports, "hooks.emitFailure", &[failure_signal("agent_warning", agent.as_deref(), &context)])?;
            return Ok(());
        }
        let task = match (is_error, &agent, &thread) {
            (true, Some(a), Some(t)) => self.task_for_thread(ports, a, t)?,
            _ => None,
        };
        let backups_at_limit = match (is_error, cause.as_str(), &agent_id) {
            (true, "usage_limit", Some(a)) => call(ports, "hooks.backupsAtLimit", &[json!(a)])?,
            _ => Value::Null,
        };
        let shown = match backups_at_limit.as_str() {
            Some("haiku") => source_text("error.agent.backupModelsOnlyHaiku", &[]),
            Some(_) => source_text("error.agent.backupModelsAtLimit", &[]),
            None if !backups_at_limit.is_null() => source_text("error.agent.backupModelsAtLimit", &[]),
            None => shown,
        };
        if let Some(task) = task {
            call(ports, "hooks.emitFailure", &[failure_signal("agent_error", agent.as_deref(), &context)])?;
            call(ports, "hooks.taskFailed", &[json!(task), json!(shown)])?;
        } else {
            call(ports, "hooks.emitError", &[json!(format!("agent_{}", notification.method)), json!(shown), opt(agent_id.as_deref()), context, opt(link.as_deref())])?;
        }
        Ok(())
    }

    /// `#providerRetried(agentId, threadId, turnId, provider, capacityMessage)`.
    pub(crate) fn provider_retried(&mut self, ports: &mut dyn TurnPorts, agent_id: Option<&str>, thread_id: Option<&str>, turn_id: Option<&str>, provider: &str, capacity: Option<String>) -> Res<()> {
        let (Some(agent), Some(thread), Some(turn)) = (some_text(agent_id), some_text(thread_id), some_text(turn_id)) else { return Ok(()) };
        if !self.running_turns.has(turn) || self.failover_turns.get(turn).is_some_and(|f| f.moves_to_backup) {
            return Ok(());
        }
        let attempts = self.turn_retries.get(turn).copied().unwrap_or(0) + 1;
        self.turn_retries.set(turn, attempts);
        call(ports, "compaction.usedPercent", &[json!(thread)])?;
        match &capacity {
            Some(message) => {
                if self.capacity_notices.contains(turn) {
                    return Ok(());
                }
                self.capacity_notices.insert(turn.to_string());
                if self.moves_to_backup_at_capacity(ports, agent, thread, turn, provider, message)? {
                    return Ok(());
                }
            }
            None => {
                if attempts < RETRY_NOTICE_ATTEMPTS || self.retry_notices.contains(turn) {
                    return Ok(());
                }
                self.retry_notices.insert(turn.to_string());
            }
        }
        call(ports, "deltas.flushTurn", &[json!(turn)])?;
        let compacts = capacity.is_none() && call_bool(ports, "compaction.retrying", &[json!(thread)])?;
        let percent = call(ports, "compaction.usedPercent", &[json!(thread)])?;
        let attempts_text = attempts.to_string();
        let text = if capacity.is_some() {
            source_text("error.backend.providerModelAtCapacity", &[])
        } else if compacts && !percent.is_null() {
            let percent_text = js_number(&percent);
            source_text("error.backend.providerRetryingLargeContext", &[("attempts", &attempts_text), ("percent", &percent_text)])
        } else {
            source_text("error.backend.providerRetrying", &[("attempts", &attempts_text)])
        };
        let model = self.turn_model(ports, agent, turn)?;
        let mut context = json!({ "provider": provider, "model": model, "turnId": turn, "severity": "warning" });
        if capacity.is_some() {
            context["causeCode"] = json!(CAPACITY_CAUSE);
        }
        call(ports, "hooks.emitError", &[json!("agent_warning"), json!(text), json!(agent), context])?;
        Ok(())
    }

    /// `#movesToBackupAtCapacity`.
    fn moves_to_backup_at_capacity(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, provider: &str, message: &str) -> Res<bool> {
        let running = self.running_turns.get(turn_id).cloned();
        let model = self.turn_model(ports, agent_id, turn_id)?;
        let failed_key = call(ports, "usageLimits.failureKey", &[json!(agent_id), model.clone()])?;
        let deliveries = self.deliveries_of_turn(ports, agent_id, turn_id)?;
        let Some(running) = running else { return Ok(false) };
        let Some(key) = failed_key.as_str().map(str::to_string) else { return Ok(false) };
        if deliveries.is_empty() || self.limited_turns.has(turn_id) || self.failover_turns.has(turn_id) || self.observed_compactions.get(thread_id).map(String::as_str) == Some(turn_id) {
            return Ok(false);
        }
        if call_bool(ports, "compaction.isCompactionTurn", &[json!(thread_id), json!(turn_id)])? {
            return Ok(false);
        }
        let public = self.public_thread_id(ports, agent_id, thread_id)?;
        if self.channel_task(ports, Some(&public), &deliveries)? {
            return Ok(false);
        }
        if deliveries.iter().any(|d| self.failover_retries.get(super::complete::delivery_id(d)).is_some_and(|keys| keys.contains(&key))) {
            return Ok(false);
        }
        let task = self.task_for_thread(ports, agent_id, thread_id)?;
        if call_bool(ports, "hooks.turnStopped", &[json!(agent_id), opt(task.as_deref()), json!(turn_id)])? {
            return Ok(false);
        }
        if !call_bool(ports, "hooks.mayFailOver", &[json!(agent_id)])? {
            return Ok(false);
        }
        self.turn_errors.set(turn_id, message.to_string());
        self.turn_causes.set(turn_id, CAPACITY_CAUSE.to_string());
        let mut held = HeldError::new(message, json!({ "causeCode": CAPACITY_CAUSE, "provider": provider, "model": model.clone(), "turnId": turn_id, "severity": "error" }));
        held.moves_to_backup = true;
        self.failover_turns.set(turn_id, held);
        let interrupted = ports.call("client.request", &[running.client.arg(), json!("turn/interrupt"), json!({ "threadId": thread_id, "turnId": turn_id })]);
        if interrupted.is_err() && self.drop_capacity_hand_off(turn_id) && self.running_turns.has(turn_id) {
            let context = json!({ "provider": provider, "model": model, "turnId": turn_id, "severity": "warning", "causeCode": CAPACITY_CAUSE });
            call(ports, "hooks.emitError", &[json!("agent_warning"), json!(source_text("error.backend.providerModelAtCapacity", &[])), json!(agent_id), context])?;
        }
        Ok(true)
    }

    /// `#dropCapacityHandOff(turnId)`.
    pub(crate) fn drop_capacity_hand_off(&mut self, turn_id: &str) -> bool {
        if !self.failover_turns.get(turn_id).is_some_and(|f| f.moves_to_backup) {
            return false;
        }
        self.failover_turns.delete(turn_id);
        self.turn_errors.delete(turn_id);
        self.turn_causes.delete(turn_id);
        true
    }

    /// `#channelTask(threadId, deliveries)`.
    pub(crate) fn channel_task(&mut self, ports: &mut dyn TurnPorts, thread_id: Option<&str>, deliveries: &[Value]) -> Res<bool> {
        if !call(ports, "conversation.channelForThread", &[opt(thread_id)])?.is_null() {
            return Ok(true);
        }
        Ok(deliveries.iter().any(super::complete::has_channel))
    }

    /// `#mayHoldError(agentId, turnId, causeCode)`.
    pub(crate) fn may_hold_error(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str, cause: &str) -> Res<bool> {
        if call_bool(ports, "hooks.mayFailOver", &[json!(agent_id)])? {
            return Ok(true);
        }
        if cause != "usage_limit" {
            return Ok(false);
        }
        let running = self.running_turns.get(turn_id).cloned();
        Ok(self.carries_work(ports, agent_id, turn_id, running.as_ref())? && call_bool(ports, "hooks.mayContinueOnBackup", &[json!(agent_id)])?)
    }

    /// `#carriesWork`.
    pub(crate) fn carries_work(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str, running: Option<&RunningTurn>) -> Res<bool> {
        let Some(running) = running else { return Ok(false) };
        if running.acted {
            return Ok(true);
        }
        Ok(self.deliveries_of_turn(ports, agent_id, turn_id)?.iter().any(|d| d.get("resumeAfterUsageLimit").is_some_and(|v| !v.is_null())))
    }

    /// `#markFailed(agentId, model, failover)`.
    pub(crate) fn mark_failed(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, model: &Value, failover: &HeldError) -> Res<()> {
        let delay = provider_reset_delay_ms(&failover.message, self.now);
        let spent = failover.quiet && delay.is_none() && is_balance_diagnostic(&failover.message);
        let cause = failover.cause();
        let not_offered = cause == "model_not_found" && failover.provider() == "claude";
        call(ports, "usageLimits.failed", &[json!(agent_id), model.clone(), delay.map_or(Value::Null, json_number), json!(spent), json!(cause == "authentication"), json!(not_offered)])?;
        Ok(())
    }

    /// `#showFailoverError(agentId, threadId, failover, showQuiet)`.
    pub(crate) fn show_failover_error(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, failover: &HeldError, show_quiet: bool) -> Res<()> {
        let task = self.task_for_thread(ports, agent_id, thread_id)?;
        if task.is_none() && (!failover.quiet || show_quiet) {
            call(ports, "hooks.emitError", &[json!("agent_error"), json!(failover.message), json!(agent_id), failover.context.clone(), opt(failover.link.as_deref())])?;
            return Ok(());
        }
        call(ports, "hooks.emitFailure", &[failure_signal("agent_error", Some(agent_id), &failover.context)])?;
        if let Some(task) = task {
            call(ports, "hooks.taskFailed", &[json!(task), json!(failover.message)])?;
        }
        Ok(())
    }

    /// `#showsRefusedCredential`.
    pub(crate) fn shows_refused_credential(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, failover: &HeldError) -> Res<bool> {
        if failover.cause() != "authentication" || failover.quiet {
            return Ok(false);
        }
        Ok(self.task_for_thread(ports, agent_id, thread_id)?.is_none())
    }

    // ------------------------------------------------------------------ provider compaction

    /// `#holdCompactionFailure(turnId, context, stalled, client, loopMessage)`.
    pub(crate) fn hold_compaction_failure(&mut self, turn_id: &str, context: Value, stalled: bool, client: &SourceInfo, loop_message: Option<String>) {
        let held = self.compaction_failures.get(turn_id).cloned();
        if held.as_ref().is_some_and(|h| h.looped) {
            return;
        }
        let looped = loop_message.is_some();
        let message = match loop_message {
            Some(m) => m,
            None => match &client.model_address_variable {
                Some(variable) if !variable.is_empty() => source_text("error.agent.compactionConnectionLostAddress", &[("provider", provider_name(&client.provider)), ("variable", variable)]),
                _ => source_text("error.agent.compactionConnectionLost", &[]),
            },
        };
        let stopped = stalled || looped || held.as_ref().is_some_and(|h| h.stalled);
        let cause = gs(&context, "causeCode").unwrap_or("").to_string();
        let mut failure = HeldError::new(&message, context);
        failure.stalled = stopped;
        failure.looped = looped;
        self.compaction_failures.set(turn_id, failure);
        self.turn_errors.set(turn_id, message);
        self.turn_causes.set(turn_id, cause);
    }

    /// `#armCompactionDeadline(agentId, threadId, turnId, client)`.
    pub(crate) fn arm_compaction_deadline(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, client: &SourceInfo) -> Res<()> {
        self.clear_compaction_deadline(ports, thread_id)?;
        let run_ms = call(ports, "compaction.runTimeoutMs", &[])?.as_i64().unwrap_or(0);
        let kind = TimerKind::CompactionDeadline { agent_id: agent_id.to_string(), thread_id: thread_id.to_string(), turn_id: turn_id.to_string(), client: client.clone(), run_ms };
        let handle = self.set_timer(ports, run_ms, kind)?;
        self.compaction_deadlines.set(thread_id, handle);
        Ok(())
    }

    /// The callback of the compaction deadline timer.
    pub(crate) fn compaction_deadline_due(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, client: &SourceInfo, _run_ms: i64) -> Res<()> {
        self.compaction_deadlines.delete(thread_id);
        if self.observed_compactions.get(thread_id).map(String::as_str) != Some(turn_id) || !self.running_turns.has(turn_id) {
            return Ok(());
        }
        let model = self.turn_model(ports, agent_id, turn_id)?;
        let context = json!({ "causeCode": "timeout", "provider": client.provider, "model": model, "turnId": turn_id, "severity": "error" });
        self.hold_compaction_failure(turn_id, context, true, client, None);
        self.interrupt_quietly(ports, client, thread_id, turn_id)
    }

    /// `#stopCompactionLoop(agentId, threadId, turnId, client)`.
    pub(crate) fn stop_compaction_loop(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, client: &SourceInfo) -> Res<()> {
        self.clear_compaction_deadline(ports, thread_id)?;
        if self.compaction_failures.get(turn_id).is_some_and(|h| h.looped) {
            return Ok(());
        }
        let model = self.turn_model(ports, agent_id, turn_id)?;
        let context = json!({ "causeCode": "context_too_long", "provider": client.provider, "model": model, "turnId": turn_id, "severity": "error" });
        let message = source_text("error.agent.compactionLoopStopped", &[("provider", provider_name(&client.provider))]);
        self.hold_compaction_failure(turn_id, context, false, client, Some(message));
        self.interrupt_quietly(ports, client, thread_id, turn_id)
    }

    /// `#clearCompactionDeadline(threadId)`.
    pub(crate) fn clear_compaction_deadline(&mut self, ports: &mut dyn TurnPorts, thread_id: &str) -> Res<()> {
        if let Some(handle) = self.compaction_deadlines.get(thread_id).cloned() {
            self.clear_timer(ports, &handle)?;
        }
        self.compaction_deadlines.delete(thread_id);
        Ok(())
    }
}

/// `String(n)` of a JS number.
pub(crate) fn js_number(value: &Value) -> String {
    match value.as_f64() {
        Some(f) if f.fract() == 0.0 && f.abs() < 1e21 => format!("{}", f as i64),
        Some(f) => {
            let text = format!("{f}");
            text
        }
        None => value.to_string(),
    }
}

/// A JS number as JSON: integral values without a fraction.
pub(crate) fn json_number(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 9.0e15 { json!(f as i64) } else { json!(f) }
}
