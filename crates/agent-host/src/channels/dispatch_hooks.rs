//! The hooks of `ChannelService` that the task dispatch asks of its owner (`ChannelHooks` of `channel-service.ts`:
//! `busy`, `usageLimited`, `failedOver`, `usageLimitBackup`, `skipAtLimit`, `retry`, `channelTurnLimit`, `routingFailed`,
//! `interrupt`, `awaitDrain`, `generate`). They are a second trait so that the hooks of the other parts
//! ([`super::hooks::ChannelHooks`]) stay as they are; a test installs its own with [`super::dispatch::set_hooks`].
//!
//! [`ServiceDispatchHooks`] answers as the object that `AgentService` passes to `new ChannelService(..)`.
//! Differences from TypeScript:
//! - `generate` with `background` is a method of its own, `generate_in_background`. Both count the usage of the turn as
//!   usage of the agent whose model it is.
//! - `skipAtLimit` cancels the open run of the request of a channel routine whose limit policy is `skip`, in the
//!   routine store (the scheduler's own `#settle` is that one row update).
//! - `interrupt` is `AgentService.interrupt(agentId, turnId, executionThreadId)` (`delivery::interrupt_execution`).
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::profile::generation::GenerationFailure;
use crate::providers::diagnostics::{is_balance_diagnostic, is_plan_limit_diagnostic};
use crate::providers::failover::{pool_backup, usage_limit_backup};
use async_trait::async_trait;
use codebot_runtime::turn_lifecycle::causes::{classify_failure, is_cause_code};
use codebot_runtime::turn_lifecycle::errors::FAILOVER_CAUSES;
use codebot_runtime::turn_lifecycle::texts::provider_reset_delay_ms;
use serde_json::Value;
use std::sync::{Arc, Mutex, PoisonError, Weak};

/// What the dispatch asks of the owner of the service.
#[async_trait(?Send)]
pub trait DispatchHooks: Send + Sync {
    /// `busy(agentId, channelId)`: the agent cannot take a turn of this channel now.
    fn busy(&self, agent_id: &str, channel_id: &str) -> bool;
    /// `usageLimited(agentId)`.
    fn usage_limited(&self, agent_id: &str) -> bool;
    /// `failedOver(agentId)`.
    fn failed_over(&self, agent_id: &str) -> bool;
    /// `usageLimitBackup(agentId)`.
    fn usage_limit_backup(&self, agent_id: &str) -> bool;
    /// `skipAtLimit(task)`.
    fn skip_at_limit(&self, _task: &Value) -> bool {
        false
    }
    /// `retry(agentId)`.
    fn retry(&self, _agent_id: &str) {}
    /// `channelTurnLimit(agentId)`: `None` is `undefined` (the service uses 1).
    fn channel_turn_limit(&self, _agent_id: &str) -> Option<i64> {
        None
    }
    /// `steersWhenBusy(agentId)`.
    fn steers_when_busy(&self, _agent_id: &str) -> bool {
        false
    }
    /// `routingFailed({ channelId, taskId, lead, error })`.
    fn routing_failed(&self, _channel_id: &str, _task_id: &str, _lead: Option<&Value>, _error: &str) {}
    /// `settleUnconfirmedStart(deliveryId)`.
    fn settle_unconfirmed_start(&self, _delivery_id: &str) {}
    /// `releaseQuestions(agentId, threadId, turnId)`.
    fn release_questions(&self, _agent_id: &str, _thread_id: &str, _turn_id: &str) {}
    /// `interrupt(agentId, turnId, threadId)`.
    async fn interrupt(&self, agent_id: &str, turn_id: &str, thread_id: &str) -> AgentResult<()>;
    /// `awaitDrain(agentId)`: the drain requests sent so far have run.
    async fn await_drain(&self, agent_id: &str) -> AgentResult<()>;
    /// `generate(lead, prompt, fallbacks)`: the text of one routing turn of the lead.
    async fn generate(&self, lead: &Value, prompt: &str, fallbacks: &[Value]) -> AgentResult<String>;
    /// `generate(lead, prompt, fallbacks, background)`: a text of the smaller model of the lead's provider, for the
    /// summary of a long chat. Its failure says nothing about the lead, except for a reached usage limit.
    async fn generate_in_background(&self, lead: &Value, prompt: &str, fallbacks: &[Value]) -> AgentResult<String> {
        self.generate(lead, prompt, fallbacks).await
    }
}

/// The hooks of `AgentService`.
pub struct ServiceDispatchHooks {
    host: Weak<AgentHost>,
}

impl ServiceDispatchHooks {
    pub fn of(host: &AgentHost) -> Self {
        Self { host: host.arc().as_ref().map_or_else(Weak::new, Arc::downgrade) }
    }

    /// `#channelHeld(agentId)`.
    fn held(host: &AgentHost, agent_id: &str) -> bool {
        let limits = host.usage_limits();
        !limits.may_drain(agent_id) && !limits.may_try(agent_id)
    }

    /// `generate(lead, prompt, fallbacks, background)`.
    async fn text_turn(&self, lead: &Value, prompt: &str, fallbacks: &[Value], background: bool) -> AgentResult<String> {
        use crate::profile::generation::{GENERATION_TIMEOUT, generate_text_observed};
        let Some(host) = self.host.upgrade() else { return Err(AgentError::text("error.backend.shuttingDown")) };
        let providers = host.providers();
        let models = crate::status::list_models(&host);
        let model_of = |agent: &Value| {
            if background {
                return crate::skill_suggestion::background_model(agent, &models);
            }
            models.iter().find(|model| text(model, "provider") == text(agent, "provider") && text(model, "id") == text(agent, "model")).cloned()
        };
        let lead_started = providers.ensure_provider(&text(lead, "provider")).await;
        let mut selected = lead.clone();
        let mut model = if lead_started.is_ok() { model_of(lead) } else { None };
        for fallback in fallbacks {
            if model.is_some() {
                break;
            }
            if providers.ensure_provider(&text(fallback, "provider")).await.is_err() {
                continue;
            }
            model = model_of(fallback);
            selected = fallback.clone();
        }
        let Some(mut model) = model else {
            return Err(match lead_started {
                Err(error) => AgentError::new(error.message()),
                Ok(()) => AgentError::text("error.backend.channelLeadModelUnavailable"),
            });
        };
        let (agent_id, model_id) = (text(&selected, "id"), text(&model, "id"));
        if background {
            model = crate::profile::service::with_background_effort(&model);
        } else if model_id == text(&selected, "model")
            && let Some(fields) = model.as_object_mut()
        {
            fields.insert("defaultReasoningEffort".into(), selected.get("reasoningEffort").cloned().unwrap_or(Value::Null));
        }
        let provider = text(&selected, "provider");
        let account = selected.get("providerAccountId").and_then(Value::as_str);
        let client = providers.create_profile_client(&provider, account).map_err(|error| AgentError::new(error.message()))?;
        if !background {
            host.usage_limits().try_started(&agent_id);
        }
        let kind = if background { "channel-summary" } else { "channel-routing" };
        let usage = crate::usage_collect::side_session_usage_observer(&host, kind, &agent_id, &provider, &model_id);
        let run = providers.profile_clients().begin(&provider);
        let refused = Mutex::new(None);
        let observe = |method: &str, params: &Value| {
            usage(method, params);
            if let Some(error) = provider_error(method, params) {
                *refused.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
            }
        };
        let answer = generate_text_observed(&client, &model, prompt, &|| run.cancelled(), GENERATION_TIMEOUT, &observe).await;
        let refused = refused.into_inner().unwrap_or_else(PoisonError::into_inner).filter(|_| !background && selected["id"] == lead["id"]);
        answer.map_err(|failure| routing_turn_failed(&host, &selected, &failure, refused.as_ref()))
    }
}

#[async_trait(?Send)]
impl DispatchHooks for ServiceDispatchHooks {
    fn busy(&self, agent_id: &str, channel_id: &str) -> bool {
        let Some(host) = self.host.upgrade() else { return false };
        if Self::held(&host, agent_id) {
            return true;
        }
        if crate::engine_routes::drain::channel_turn_full(&host, agent_id, channel_id).unwrap_or(false) {
            return true;
        }
        if !crate::threads::tasks::one_turn_at_a_time(&host, agent_id).unwrap_or(false) {
            return false;
        }
        let active = |snapshot: &Value| snapshot.get("activeTurnId").is_some_and(|turn| !turn.is_null() && turn != "");
        let (working, tasks) = host
            .conversation()
            .with(&host, |runtime| (runtime.working_snapshot(agent_id), runtime.working_task_snapshots(agent_id)))
            .unwrap_or_default();
        working.as_ref().is_some_and(active)
            || host.mailbox().with(|mailbox| mailbox.next_queued(agent_id, None)).ok().flatten().is_some()
            || host.mailbox().with(|mailbox| mailbox.lane_active(agent_id, None))
            || tasks.iter().any(active)
    }

    fn usage_limited(&self, agent_id: &str) -> bool {
        self.host.upgrade().is_some_and(|host| Self::held(&host, agent_id))
    }

    fn failed_over(&self, agent_id: &str) -> bool {
        let Some(host) = self.host.upgrade() else { return false };
        host.store().ok().is_some_and(|store| store.get(agent_id).is_some())
            && host.usage_limits().passes_over(agent_id)
            && self.usage_limit_backup(agent_id)
    }

    fn usage_limit_backup(&self, agent_id: &str) -> bool {
        let Some(host) = self.host.upgrade() else { return false };
        crate::providers::failover::usage_limit_backup(&host, agent_id, false).is_some()
            || crate::providers::failover::pool_backup(&host, agent_id)
    }

    fn retry(&self, agent_id: &str) {
        if let Some(host) = self.host.upgrade() {
            host.usage_limits().retry(agent_id);
        }
    }

    fn routing_failed(&self, channel_id: &str, task_id: &str, lead: Option<&Value>, error: &str) {
        let Some(host) = self.host.upgrade() else { return };
        let part = |key: &str| lead.and_then(|lead| lead[key].as_str()).unwrap_or_default();
        let (provider, model, effort) = (part("provider"), part("model"), part("reasoningEffort"));
        let cause = host.redact_mcp(error);
        tracing::warn!(channel_id, task_id, provider, model, effort, %cause, "channel_coordination_failed");
    }

    fn channel_turn_limit(&self, agent_id: &str) -> Option<i64> {
        let host = self.host.upgrade()?;
        crate::engine_routes::drain::channel_turn_limit(&host, agent_id).ok()
    }

    fn settle_unconfirmed_start(&self, delivery_id: &str) {
        if let Some(host) = self.host.upgrade() {
            crate::engine_routes::drain::settle_unconfirmed_start(&host, delivery_id);
        }
    }

    fn release_questions(&self, agent_id: &str, thread_id: &str, turn_id: &str) {
        let Some(host) = self.host.upgrade() else { return };
        let released = crate::attention::step(&host, |registry, ports| registry.release_for_user_message(ports, agent_id, thread_id, turn_id));
        if let Err(error) = released {
            tracing::warn!(agent_id, error = %error.message, "The questions of the turn were not released.");
        }
    }

    fn skip_at_limit(&self, task: &Value) -> bool {
        let Some(host) = self.host.upgrade() else { return false };
        let (channel_id, request_id) = (task["channelId"].as_str().unwrap_or_default(), task["requestMessageId"].as_str().unwrap_or_default());
        let settled = super::store::store(&host).db(|db| {
            let routines = codebot_db::routines::RoutineStore::new(db, "channel")?;
            let Some(run) = routines.open_runs(channel_id)?.into_iter().find(|run| run["handleId"].as_str() == Some(request_id)) else { return Ok(false) };
            let routine_id = run["routineId"].as_str().unwrap_or_default();
            if routines.get_record(channel_id, routine_id)?.is_none_or(|record| record["limitPolicy"] != "skip") {
                return Ok(false);
            }
            let (uuid, now) = (uuid::Uuid::new_v4().to_string(), codebot_db::schema::now_iso());
            routines.update_run_status(run["id"].as_str().unwrap_or_default(), "cancelled", None, &uuid, &now)?;
            Ok(true)
        });
        settled.unwrap_or_else(|error| {
            tracing::warn!(error = %error.message, "A channel routine run could not be skipped at the limit.");
            false
        })
    }

    async fn interrupt(&self, agent_id: &str, turn_id: &str, thread_id: &str) -> AgentResult<()> {
        let Some(host) = self.host.upgrade() else { return Ok(()) };
        crate::delivery::interrupt_execution(&host, agent_id, turn_id, Some(thread_id)).await
    }

    async fn await_drain(&self, agent_id: &str) -> AgentResult<()> {
        let Some(host) = self.host.upgrade() else { return Ok(()) };
        if let Some(wait) = crate::engine_routes::drain::task_for(&host, Some(agent_id)) {
            wait.await;
        }
        Ok(())
    }

    async fn generate(&self, lead: &Value, prompt: &str, fallbacks: &[Value]) -> AgentResult<String> {
        self.text_turn(lead, prompt, fallbacks, false).await
    }

    async fn generate_in_background(&self, lead: &Value, prompt: &str, fallbacks: &[Value]) -> AgentResult<String> {
        self.text_turn(lead, prompt, fallbacks, true).await
    }
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// The last error that the provider sent in a routing turn.
struct ProviderFault {
    cause: String,
    message: String,
}

fn provider_error(method: &str, params: &Value) -> Option<ProviderFault> {
    if method != "error" || !params.is_object() || params.get("willRetry") == Some(&Value::Bool(true)) {
        return None;
    }
    let error = params.get("error").filter(|error| error.is_object());
    let said = |value: &Value| value.get("message").and_then(Value::as_str).map(str::to_string);
    let message = said(params).or_else(|| error.and_then(said)).unwrap_or_default();
    let named = params.get("causeCode").and_then(Value::as_str).filter(|cause| is_cause_code(cause)).map(str::to_string);
    Some(ProviderFault { cause: named.unwrap_or_else(|| classify_failure(error, &message)), message })
}

/// A failed routing turn: the usage limits hear of a spent limit, or of a provider that fails while the lead has a
/// backup. `fault` is the error of the lead's own provider; the group chat shows what it means.
fn routing_turn_failed(host: &Arc<AgentHost>, agent: &Value, failure: &GenerationFailure, fault: Option<&ProviderFault>) -> AgentError {
    let (agent_id, model) = (text(agent, "id"), text(agent, "model"));
    let resets_at = match failure {
        GenerationFailure::UsageLimit { resets_at, .. } => Some(*resets_at),
        other => is_plan_limit_diagnostic(other.message()).then_some(None),
    };
    if let Some(resets_at) = resets_at {
        host.usage_limits().reached(&agent_id, resets_at, Some(&model));
    } else if let Some(fault) = fault.filter(|fault| FAILOVER_CAUSES.contains(&fault.cause.as_str()))
        && (usage_limit_backup(host, &agent_id, false).is_some() || pool_backup(host, &agent_id))
    {
        let (provider, cause) = (text(agent, "provider"), fault.cause.as_str());
        tracing::info!(provider, model, cause, "A provider error stopped a routing turn, so the lead moves to its backup model.");
        let delay = provider_reset_delay_ms(&fault.message, codebot_db::schema::now_millis());
        let spent = delay.is_none() && is_balance_diagnostic(&fault.message);
        host.usage_limits().failed(&agent_id, Some(&model), delay, spent, cause == "authentication", false);
    }
    let failed = !matches!(failure, GenerationFailure::UsageLimit { .. }) && failure.message() == crate::texts::text("error.agent.profileFailed");
    match fault.filter(|_| failed).and_then(|fault| lead_failure_key(&fault.cause)) {
        Some(key) => AgentError::text(key),
        None => AgentError::new(failure.message()),
    }
}

/// `channelLeadFailureText(causeCode)`.
fn lead_failure_key(cause: &str) -> Option<&'static str> {
    Some(match cause {
        "provider_unavailable" | "rate_limit" => "error.backend.channelLeadBusy",
        "network" => "error.backend.channelLeadOffline",
        "authentication" => "error.backend.channelLeadSignIn",
        "model_not_found" => "error.backend.channelLeadModelGone",
        "invalid_request" => "error.backend.channelLeadRefused",
        _ => return None,
    })
}
