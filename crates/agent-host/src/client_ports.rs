//! The `client.*` ports of the engines: the members of a provider client (`AgentClient` of TS). The engines name the
//! client in the first argument (`{ "$client": id }`); a call with no client argument uses the client of the request
//! (`HostPortServer.handle`: `path[0] === "client"`).
//!
//! - A request to the provider (`request`, the thread calls) runs on the async client ([`RuntimeClient`]) and is
//!   answered later, so the agent thread does not wait for the provider.
//! - A member that the engine client answers at once (`contextWindow`, `running`, `mcpToolsFixedAtStart`,
//!   `catalogAsMcpTools`) reads the engine client.
//! - `wakesAfterBackgroundWork` may ask the provider: it runs on its own thread.
//!
//! Owner: RT-WIRE3.
use crate::captured_steps::read_captured_steps;
use crate::host::AgentHost;
use crate::ports::{Answer, PortRequest, SharedClient};
use crate::providers::client::{ClientFailure, RuntimeClient};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

const STOPPED: &str = "The agent service has stopped.";

/// The client of the call and the index of its first method argument.
fn target(request: &PortRequest<'_>) -> Result<(SharedClient, usize), String> {
    match request.ports().decode_client(request.arg(0))? {
        Some(client) => Ok((client, 1)),
        None => Ok((request.client()?, 0)),
    }
}

/// The async client of a client value (`None`: the client stopped and has no async face).
fn async_client(host: &AgentHost, client: &SharedClient) -> Result<Arc<dyn RuntimeClient>, String> {
    host.providers().runtime_client(client).ok_or_else(|| "The provider client has stopped.".to_string())
}

/// The text of a failed client call, as the TypeScript error's message.
fn failure_text(failure: ClientFailure) -> String {
    failure.message()
}

/// The methods that start a provider session or turn in the working folder `params.cwd`.
const WORKING_FOLDER_METHODS: [&str; 4] = ["thread/start", "thread/resume", "thread/fork", "turn/start"];
/// A cloud folder can answer slowly; after this time the provider starts without the check.
const WORKING_FOLDER_CHECK_LIMIT: Duration = Duration::from_secs(5);

/// Before a provider starts in its working folder: the folder must be readable. A folder that macOS refused (privacy)
/// or that is missing fails the request with the text of `folder_access::folder_message`, so the CLI does not start,
/// the delivery fails once with a clear text and nothing retries it.
async fn working_folder_check(method: &str, params: &Value) -> Result<(), String> {
    if !WORKING_FOLDER_METHODS.contains(&method) {
        return Ok(());
    }
    let Some(cwd) = params.get("cwd").and_then(Value::as_str).filter(|cwd| !cwd.trim().is_empty()).map(str::to_string) else {
        return Ok(());
    };
    let check = tokio::task::spawn_blocking(move || codebot_runtime::folder_access::check_working_folder(&cwd));
    match tokio::time::timeout(WORKING_FOLDER_CHECK_LIMIT, check).await {
        Ok(Ok(Err(text))) => {
            tracing::warn!(method, "A provider did not start: its working folder can't be read.");
            Err(text)
        }
        _ => Ok(()),
    }
}

/// The time limit of `turn-lifecycle.ts` for the work steps of a turn that goes on.
const CAPTURED_STEPS_LIMIT: Duration = Duration::from_secs(2);

/// `timeoutMs` of `request(method, params, decoder, timeoutMs)`: a number of milliseconds, or the client's default.
fn timeout_of(value: &Value) -> Option<Duration> {
    value.as_f64().filter(|ms| ms.is_finite() && *ms >= 0.0).map(|ms| Duration::from_millis(ms as u64))
}

/// Runs `work` on a thread of its own (a member that may block on the provider) and answers with its result.
fn off_thread<T, F>(name: &'static str, work: F) -> Answer
where
    T: Into<Value> + Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    let (send, answer) = tokio::sync::oneshot::channel();
    let spawned = std::thread::Builder::new().name(format!("codebot-{name}")).spawn(move || {
        let _ = send.send(work());
    });
    if let Err(error) = spawned {
        return Answer::Now(Err(format!("The client call {name} could not start: {error}")));
    }
    Answer::Later(Box::pin(async move {
        match answer.await {
            Ok(result) => result.map(Into::into),
            Err(_) => Err(format!("The client call {name} stopped.")),
        }
    }))
}

/// An async client call, answered later.
fn later<F, Fut>(request: &PortRequest<'_>, host: &AgentHost, work: F) -> Answer
where
    F: FnOnce(Arc<dyn RuntimeClient>) -> Fut,
    Fut: Future<Output = Result<Value, String>> + 'static,
{
    let client = match target(request).and_then(|(client, _)| async_client(host, &client)) {
        Ok(client) => client,
        Err(error) => return Answer::Now(Err(error)),
    };
    Answer::Later(Box::pin(work(client)))
}

/// A text argument after the client.
fn text_at(request: &PortRequest<'_>, first: usize, index: usize) -> Result<String, String> {
    request.str_arg(first + index).map(str::to_string)
}

/// The `client.*` ports of the engines in `scope`.
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    let answer_async = |name: &str, handler: fn(&Arc<AgentHost>, &mut PortRequest<'_>) -> Answer| {
        let host = weak.clone();
        ports.answer_async(scope, name, move |request| match host.upgrade() {
            Some(host) => handler(&host, request),
            None => Answer::Now(Err(STOPPED.into())),
        });
    };

    // `request(method, params, decoder, timeoutMs)`.
    answer_async("client.request", |host, request| {
        let read = target(request).and_then(|(client, first)| {
            let method = text_at(request, first, 0)?;
            let params = request.arg(first + 1).clone();
            Ok((client, method, params, timeout_of(request.arg(first + 2))))
        });
        let (client, method, mut params, timeout) = match read {
            Ok(read) => read,
            Err(error) => return Answer::Now(Err(error)),
        };
        let runtime = match async_client(host, &client) {
            Ok(runtime) => runtime,
            Err(error) => return Answer::Now(Err(error)),
        };
        if method == "turn/start" {
            crate::plan_mode::prepare_turn(host, runtime.provider(), &mut params);
        }
        Answer::Later(Box::pin(async move {
            working_folder_check(&method, &params).await?;
            runtime.request(&method, params, timeout).await.map_err(|failure| failure.port_text(runtime.provider()))
        }))
    });
    // `releaseThread?(threadId, resumes)`.
    answer_async("client.releaseThread", |host, request| {
        let read = target(request).and_then(|(_, first)| {
            Ok((text_at(request, first, 0)?, request.arg(first + 1).as_bool().unwrap_or(false)))
        });
        let (thread, resumes) = match read {
            Ok(read) => read,
            Err(error) => return Answer::Now(Err(error)),
        };
        later(request, host, move |client| async move {
            client.release_thread(&thread, resumes).await.map(|()| Value::Null).map_err(failure_text)
        })
    });
    answer_async("client.archiveThread", |host, request| {
        let thread = match target(request).and_then(|(_, first)| text_at(request, first, 0)) {
            Ok(thread) => thread,
            Err(error) => return Answer::Now(Err(error)),
        };
        later(request, host, move |client| async move {
            client.archive_thread(&thread).await.map(|()| Value::Null).map_err(|failure| failure.port_text(client.provider()))
        })
    });
    answer_async("client.newestTurnId", |host, request| {
        let thread = match target(request).and_then(|(_, first)| text_at(request, first, 0)) {
            Ok(thread) => thread,
            Err(error) => return Answer::Now(Err(error)),
        };
        later(request, host, move |client| async move {
            let newest = client.newest_turn_id(&thread).await;
            newest.map(|turn| turn.map_or(Value::Null, Value::String)).map_err(|failure| failure.port_text(client.provider()))
        })
    });
    answer_async("client.nameThread", |host, request| {
        let read = target(request).and_then(|(_, first)| Ok((text_at(request, first, 0)?, text_at(request, first, 1)?)));
        let (thread, name) = match read {
            Ok(read) => read,
            Err(error) => return Answer::Now(Err(error)),
        };
        later(request, host, move |client| async move {
            client.name_thread(&thread, &name).await.map(|()| Value::Null).map_err(failure_text)
        })
    });
    answer_async("client.holdsBackgroundWork", |host, request| {
        let thread = match target(request).and_then(|(_, first)| text_at(request, first, 0)) {
            Ok(thread) => thread,
            Err(error) => return Answer::Now(Err(error)),
        };
        later(request, host, move |client| async move {
            client.holds_background_work(&thread).await.map(Value::Bool).map_err(failure_text)
        })
    });
    // `wakeAfterLostWork?(threadId)`: the turn engine does not wait for the new process.
    answer_async("client.wakeAfterLostWork", |host, request| {
        let read = target(request).and_then(|(client, first)| Ok((async_client(host, &client)?, text_at(request, first, 0)?)));
        Answer::Now(read.map(|(client, thread)| {
            host.spawn(move |_| async move {
                if let Err(failure) = client.wake_after_lost_work(&thread).await {
                    let error = codebot_runtime::redaction::redact_text(&failure.message());
                    let provider = client.provider();
                    tracing::warn!(provider, %error, "The agent got no turn after its provider process stopped its background work.");
                }
            });
            Value::Null
        }))
    });
    // `readCapturedSteps(client, threadId, turnId?)`, with the time limit of the caller.
    answer_async("handoffToolSteps.readCapturedSteps", |host, request| {
        let read = target(request).and_then(|(_, first)| {
            let turn = request.arg(first + 1).as_str().map(str::to_string);
            Ok((text_at(request, first, 0)?, turn, timeout_of(request.arg(first + 2)).unwrap_or(CAPTURED_STEPS_LIMIT)))
        });
        let (thread, turn, limit) = match read {
            Ok(read) => read,
            Err(error) => return Answer::Now(Err(error)),
        };
        later(request, host, move |client| async move {
            read_captured_steps(client.as_ref(), &thread, turn, limit).await.map_err(failure_text)
        })
    });
    // `wakesAfterBackgroundWork?(threadId)`: the engine client may ask the provider, so it runs off the agent thread.
    answer_async("client.wakesAfterBackgroundWork", |_, request| {
        let read = target(request).and_then(|(client, first)| Ok((client, text_at(request, first, 0)?)));
        let (client, thread) = match read {
            Ok(read) => read,
            Err(error) => return Answer::Now(Err(error)),
        };
        off_thread("wakes-after-background-work", move || {
            let mut client = client.lock().unwrap_or_else(PoisonError::into_inner);
            client
                .wakes_after_background_work(&thread)
                .map_err(|error| codebot_runtime::provider_request::client_error_text(&error))
        })
    });

    let answer = |name: &str, handler: fn(&mut PortRequest<'_>) -> Result<Value, String>| {
        ports.answer(scope, name, handler);
    };
    // `contextWindow?(threadId)`: the model's window in tokens, or `null`.
    answer("client.contextWindow", |request| {
        let (client, first) = target(request)?;
        let thread = text_at(request, first, 0)?;
        let window = client.lock().unwrap_or_else(PoisonError::into_inner).context_window(&thread);
        Ok(window.map_or(Value::Null, |window| json!(window)))
    });
    answer("client.running", |request| {
        let (client, _) = target(request)?;
        Ok(json!(client.lock().unwrap_or_else(PoisonError::into_inner).running()))
    });
    answer("client.mcpToolsFixedAtStart", |request| {
        let (client, first) = target(request)?;
        let thread = text_at(request, first, 0)?;
        Ok(json!(client.lock().unwrap_or_else(PoisonError::into_inner).mcp_tools_fixed_at_start(&thread)))
    });
    answer("client.catalogAsMcpTools", |request| {
        let (client, first) = target(request)?;
        let model = request.arg(first).as_str().unwrap_or_default().to_string();
        Ok(json!(client.lock().unwrap_or_else(PoisonError::into_inner).catalog_as_mcp_tools(&model)))
    });
    answer("client.sessionMcpServerName", |request| {
        let (client, first) = target(request)?;
        let config = request.arg(first).clone();
        let workspace = request.arg(first + 1).as_str().map(str::to_string);
        let name = client.lock().unwrap_or_else(PoisonError::into_inner).session_mcp_server_name(&config, workspace.as_deref());
        Ok(json!(name))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeout_is_whole_milliseconds_or_the_default() {
        assert_eq!(timeout_of(&json!(10_000)), Some(Duration::from_secs(10)));
        assert_eq!(timeout_of(&Value::Null), None);
        assert_eq!(timeout_of(&json!(-1)), None);
    }

    #[tokio::test]
    async fn a_provider_start_in_a_missing_folder_fails_before_the_cli_starts() {
        let dir = tempfile::tempdir().unwrap();
        let readable = dir.path().to_string_lossy().into_owned();
        let missing = dir.path().join("gone").to_string_lossy().into_owned();
        assert_eq!(working_folder_check("turn/start", &json!({ "cwd": readable })).await, Ok(()));
        let failure = working_folder_check("thread/start", &json!({ "cwd": missing })).await.unwrap_err();
        assert!(failure.starts_with(codebot_runtime::folder_access::MISSING_PREFIX), "{failure}");
        assert_eq!(working_folder_check("model/list", &json!({ "cwd": missing })).await, Ok(()));
        assert_eq!(working_folder_check("turn/start", &json!({})).await, Ok(()));
    }

    #[test]
    fn a_failed_request_keeps_its_kind_for_the_engines() {
        let value = |failure: ClientFailure, provider: &str| -> Value { serde_json::from_str(&failure.port_text(provider)).unwrap() };
        let kind = |failure: ClientFailure| value(failure, "codex")["kind"].as_str().unwrap().to_string();
        let own_turn = value(ClientFailure::TurnActive("Claude is busy with a turn of its own.".into()), "claude");
        assert_eq!(own_turn, json!({ "kind": "ProviderTurnActiveError", "message": "Claude is busy with a turn of its own." }));
        assert_eq!(kind(ClientFailure::SessionBusy("x".into())), "ProviderSessionBusyError");
        assert_eq!(kind(ClientFailure::Stopped("x".into())), "ProviderStoppedError");
        assert_eq!(kind(ClientFailure::ModelLimited("x".into())), "ProviderModelLimitedError");
        assert_eq!(kind(ClientFailure::MissingSession("x".into())), "MissingPiSessionError");
        assert_eq!(value(ClientFailure::MissingSession("x".into()), "claude")["kind"], "MissingClaudeSessionError");
        let timeout = value(ClientFailure::Timeout { provider_name: "Codex".into(), method: "turn/start".into() }, "codex");
        assert!(codebot_runtime::provider_errors::is_request_timeout(&timeout, "turn/start"));
        assert_eq!(timeout["providerName"], "Codex");
        let gone = value(ClientFailure::Rpc { code: -32600, message: "thread not found: thr_1".into(), data: None }, "codex");
        assert!(codebot_runtime::provider_errors::is_missing_provider_session_error(&gone, "codex"));
        assert_eq!(ClientFailure::Other("x".into()).port_text("codex"), "x");
    }
}
