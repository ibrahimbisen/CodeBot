//! The `providers.*` ports that the engines call (the `providers` member of the TS port tables of `agent-service.ts`:
//! the turn route, the drain scheduler, boot recovery and the thread engine). Each scope's owner calls
//! [`register_ports`] for its scope: RT-WIRE3 for "turns", AGENT-ENGINES for "drain", "boot" and "threads".
//!
//! A failure that the engines tell apart by kind goes out as the JSON text of the TS error (`{ kind, message, ... }`,
//! read by `StartError::of`); any other failure is its message.
use super::client::ClientFailure;
use super::{ProviderError, ProviderRuntime};
use crate::host::AgentHost;
use crate::ports::{Answer, PortRequest, PortResult, SharedClient};
use serde_json::{Value, json};
use std::sync::{Arc, Weak};

/// The text of a failed port call.
pub fn port_error(error: &ProviderError) -> String {
    match error {
        ProviderError::SignIn(message) => json!({ "kind": "ProviderSignInError", "message": message }).to_string(),
        ProviderError::Cli(error) => {
            json!({ "kind": "CodexCliError", "message": error.message, "code": error.code }).to_string()
        }
        ProviderError::Client(ClientFailure::Timeout { provider_name, .. }) => {
            json!({ "kind": "RequestTimeoutError", "message": error.message(), "providerName": provider_name })
                .to_string()
        }
        ProviderError::Client(ClientFailure::Stopped(message)) => {
            json!({ "kind": "ProviderStoppedError", "message": message }).to_string()
        }
        ProviderError::Client(ClientFailure::TurnActive(message) | ClientFailure::SessionBusy(message)) => {
            json!({ "kind": "ProviderSessionBusyError", "message": message }).to_string()
        }
        other => other.message(),
    }
}

/// The `hooks.*` ports of the turn engine that AGENT-PROV answers: `emitRuntimeSnapshot` and the failover checks
/// (`#mayFailOver`, `#backupReadyAt`, `#backupsAtLimit`, `#poolHasOtherAccount`, `#mayContinueStoppedWork`).
fn register_hooks(host: &Arc<AgentHost>, scope: &'static str) {
    use super::failover;
    let ports = host.ports();
    let with_agent = |weak: Weak<AgentHost>, check: fn(&AgentHost, &str) -> Value| {
        move |request: &mut PortRequest<'_>| -> PortResult {
            let host = weak.upgrade().ok_or_else(not_ready)?;
            let agent_id = request.arg(0).as_str().unwrap_or_default().to_string();
            Ok(check(&host, &agent_id))
        }
    };
    let weak = Arc::downgrade(host);
    ports.answer(scope, "hooks.signInWait", move |request| {
        let host = weak.upgrade().ok_or_else(not_ready)?;
        let agent_id = request.arg(0).as_str().unwrap_or_default();
        let provider = request.arg(1).as_str().unwrap_or_default();
        host.providers().sign_in_waits().note(agent_id, provider);
        Ok(Value::Null)
    });
    let weak = Arc::downgrade(host);
    ports.answer(scope, "hooks.emitRuntimeSnapshot", move |_| {
        let host = weak.upgrade().ok_or_else(not_ready)?;
        crate::status::emit_runtime_snapshot(&host);
        Ok(Value::Null)
    });
    let weak = Arc::downgrade(host);
    ports.answer(scope, "hooks.mayFailOver", with_agent(weak.clone(), |host, id| json!(failover::may_fail_over(host, id))));
    ports.answer(scope, "hooks.backupReadyAt", with_agent(weak.clone(), |host, id| json!(failover::backup_ready_at(host, id))));
    ports.answer(scope, "hooks.backupsAtLimit", with_agent(weak.clone(), |host, id| json!(failover::backups_at_limit(host, id))));
    ports.answer(
        scope,
        "hooks.poolHasOtherAccount",
        with_agent(weak.clone(), |host, id| json!(failover::pool_has_other_account(host, id))),
    );
    ports.answer(
        scope,
        "hooks.mayContinueOnBackup",
        with_agent(weak, |host, id| json!(failover::may_continue_stopped_work(host, id))),
    );
}

fn not_ready() -> String {
    crate::error::AgentError::text("error.app.notReady").message
}

fn runtime_of(host: &Weak<AgentHost>) -> Result<Arc<ProviderRuntime>, String> {
    let host = host.upgrade().ok_or_else(not_ready)?;
    Ok(Arc::clone(host.providers()))
}

fn encode(request: &mut PortRequest<'_>, client: Option<SharedClient>, provider: &str) -> Value {
    match client {
        Some(client) => {
            let reads_history = client.lock().map(|client| client.members().read_history).unwrap_or(false);
            request.ports().encode_client(&client, provider, reads_history)
        }
        None => Value::Null,
    }
}

/// A provider argument. A value that is no text (an agent with no provider) is no provider: the TS map lookups find
/// nothing for it.
fn provider_arg(request: &PortRequest<'_>, index: usize) -> String {
    request.arg(index).as_str().unwrap_or_default().to_string()
}

/// Answers the `providers.*` ports of `scope` with the host's provider runtime.
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    let now = |weak: &Weak<AgentHost>, work: fn(&ProviderRuntime, &mut PortRequest<'_>) -> PortResult| {
        let weak = weak.clone();
        move |request: &mut PortRequest<'_>| -> PortResult { work(&*runtime_of(&weak)?, request) }
    };
    ports.answer(scope, "providers.isReady", now(&weak, |runtime, _| Ok(json!(runtime.is_ready()))));
    ports.answer(scope, "providers.status", now(&weak, |runtime, _| Ok(runtime.status())));
    ports.answer(scope, "providers.listModels", now(&weak, |runtime, _| Ok(json!(runtime.list_models()))));
    ports.answer(
        scope,
        "providers.signInRequired",
        now(&weak, |runtime, request| Ok(json!(runtime.sign_in_required(&provider_arg(request, 0))))),
    );
    ports.answer(
        scope,
        "providers.reloadPending",
        now(&weak, |runtime, request| Ok(json!(runtime.reload_pending(&provider_arg(request, 0))))),
    );
    ports.answer(
        scope,
        "providers.isReplacingCli",
        now(&weak, |runtime, request| Ok(json!(runtime.is_replacing_cli(&provider_arg(request, 0))))),
    );
    ports.answer(
        scope,
        "providers.configRevision",
        now(&weak, |runtime, request| Ok(json!(runtime.config_revision(&request.client_arg(0)?)))),
    );
    ports.answer(
        scope,
        "providers.agentClientCurrent",
        now(&weak, |runtime, request| Ok(json!(runtime.agent_client_current(request.arg(0))))),
    );
    ports.answer(
        scope,
        "providers.agentClientRunning",
        now(&weak, |runtime, request| Ok(json!(runtime.agent_client_running(request.arg(0))))),
    );
    ports.answer(
        scope,
        "providers.accountModels",
        now(&weak, |runtime, request| Ok(json!(runtime.account_models(&provider_arg(request, 0), request.arg(1).as_str())))),
    );
    ports.answer(
        scope,
        "providers.clientForAgent",
        now(&weak, |runtime, request| {
            let agent = request.arg(0).clone();
            let client = runtime.client_for_agent(&agent);
            Ok(encode(request, client, &super::runtime::provider_for_agent(&agent)))
        }),
    );
    ports.answer(
        scope,
        "providers.runningAgentClient",
        now(&weak, |runtime, request| {
            let agent = request.arg(0).clone();
            let client = runtime.running_agent_client(&agent);
            Ok(encode(request, client, &super::runtime::provider_for_agent(&agent)))
        }),
    );
    register_hooks(host, scope);
    // The Codex sign-in flow is not in the Rust runtime yet: it does what TS does without it.
    ports.answer(
        scope,
        "providers.refreshUsageAfterLimit",
        now(&weak, |runtime, request| {
            runtime.refresh_usage_after_limit(&request.client_arg(0)?);
            Ok(Value::Null)
        }),
    );
    ports.answer(
        scope,
        "providers.applyPushedUsage",
        now(&weak, |runtime, request| {
            runtime.apply_pushed_usage(&request.client_arg(0)?, request.arg(1));
            Ok(Value::Null)
        }),
    );
    ports.answer(scope, "providers.completeCodexLogin", |_| Ok(Value::Null));
    let weak_for = weak.clone();
    ports.answer_async(scope, "providers.ensureAgentClient", move |request| {
        let Some(host) = weak_for.upgrade() else {
            return Answer::Now(Err(not_ready()));
        };
        let (runtime, ports) = (Arc::clone(host.providers()), Arc::clone(host.ports()));
        let agent = request.arg(0).clone();
        Answer::Later(Box::pin(async move {
            let client = runtime.ensure_agent_client(&agent).await.map_err(|error| port_error(&error))?;
            let reads_history = client.lock().map(|client| client.members().read_history).unwrap_or(false);
            Ok(ports.encode_client(&client, &super::runtime::provider_for_agent(&agent), reads_history))
        }))
    });
    let weak_for = weak;
    ports.answer_async(scope, "providers.refreshProvider", move |request| {
        let runtime = match runtime_of(&weak_for) {
            Ok(runtime) => runtime,
            Err(error) => return Answer::Now(Err(error)),
        };
        let provider = provider_arg(request, 0);
        Answer::Later(Box::pin(async move { runtime.refresh_provider(&provider).await.map_err(|error| port_error(&error)) }))
    });
}
