//! `provider-host`: one process that runs Codex app-server and ACP clients for the Electron main
//! process (flag CODEBOT_RUST_PROVIDERS). Line-delimited JSON on stdin/stdout, stderr for logs.
//!
//! In:  `{"id":1,"op":"open","client":"c1","kind":"codex"|"acp","executable":"..","args":[..],
//!        "env":{..},"configOverrides":[..],"timeoutMs":30000}`
//!      ops: open, stop, close, request{method,params,timeoutMs}, notify, respond{requestId,result},
//!      respondError{requestId,code,message}, releaseThread, archiveThread, holdsBackgroundWork,
//!      replaceForNextTurn{threadIds}, models{provider} (paged model/list through models.rs),
//!      cancel{sessionId} (acp), readHistory{threadId,items,historyId} (codex; streams `history`
//!      events {historyId,fragment}, resolves when done), historyStop{historyId}, shutdown.
//!      kind "acp-facade": the whole ACP facade in Rust (`AcpFacade`): open takes `flavor` (key), `label`,
//!      `discoveryCwd`, `turnStallMs`, `mcpServers` (ACP form), `steerExtension`, `provider`, `allowNoModels`,
//!      `noModelsWhenSignedOut`, `signInMessage`, `account` {email,planType}, `authenticate` (method id),
//!      `profileGeneration` (permission requests are cancelled), `kimi` {python, signInCheck, agentEnvironment} (the
//!      built-in Kimi account readers; a request may carry `codebotAgentEnvironment` to replace that environment);
//!      `request{method,params}` serves initialize, account/read, account/rateLimits/read, plugin/list, model/list,
//!      thread/start|resume|read (params may carry `model`, `effort`, `dynamicTools`, `codebotMcpServers`,
//!      `codebotBridgeServers`), turn/start|steer|interrupt (Codex-shaped; input text, mention, localImage,
//!      preparedImage; `model`, `effort`, `sessionSettings`, `answerOptional`, `clientTurnId`),
//!      codebot/sessionSettings/read|set;
//!      `respond{requestId,result}` answers `request` events; events `notification|request|diagnostic|exit`.
//!      kind "pipe" (optional `prepared: bool` = executable/args are the final command, value is the Windows verbatim flag): raw CLI process for the TS ACP facade. `write{line}` (no reply when `id` is
//!      absent) queues a stdin line; events `line{line}`, `diagnostic`, `exit{message,detail,code,signal}`.
//! Out: `{"id":1,"result":..}` or `{"id":1,"error":{"message":..,"timeout":bool}}`, and events
//!      `{"event":"notification"|"request"|"diagnostic"|"exit"|"update","client":"c1",...}`.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use codebot_providers::acp::{AcpClient, AcpConfig, AcpEvent};
use codebot_providers::acp_facade::{AcpFacade, FacadeEvent, FacadeOptions, RunCommand};
use codebot_providers::acp_flavor::flavor_from_key;
use codebot_providers::codex::{ClientError, CodexClient, CodexConfig, Event, is_turn_context_block};
use codebot_providers::pipe::{PipeClient, PipeEvent};
use codebot_providers::models::{ReadError, read_models};
use codebot_providers::rpc::RpcError;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

#[derive(Clone)]
enum Handle {
    Codex(CodexClient),
    Acp(AcpClient),
    Facade(AcpFacade),
    Pipe(PipeClient),
}

type Out = mpsc::UnboundedSender<Value>;
type Clients = Arc<Mutex<HashMap<String, Handle>>>;
type Histories = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

fn histories() -> &'static Histories {
    static HISTORIES: OnceLock<Histories> = OnceLock::new();
    HISTORIES.get_or_init(Histories::default)
}

fn error_json(error: &ClientError) -> Value {
    let timeout = matches!(error, ClientError::Rpc(RpcError::Timeout { .. } | RpcError::TimedOut(_)));
    let code = match error {
        ClientError::Rpc(RpcError::Remote { code, .. }) => json!(code),
        _ => Value::Null,
    };
    let kind = match error {
        ClientError::SessionBusy | ClientError::AcpSessionBusy(_) => "sessionBusy",
        ClientError::NotRunning(_) => "notRunning",
        ClientError::TurnActive(_) => "turnActive",
        ClientError::Rpc(RpcError::ProcessExit { .. }) => "exit",
        _ => "error",
    };
    json!({ "message": error.to_string(), "timeout": timeout, "code": code, "kind": kind })
}

fn text<'a>(params: &'a Value, key: &str) -> &'a str {
    params.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn run_command_of(value: &Value) -> Option<RunCommand> {
    Some(RunCommand {
        executable: value.get("executable")?.as_str()?.to_owned(),
        args: value.get("args")?.as_array()?.iter().map(|argument| argument.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>()?,
        windows_verbatim: value.get("windowsVerbatim").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn name_key_of(params: &Value) -> String {
    text(params, "client").to_owned()
}

/// The `kimi` open option: the Kimi account readers of the built-in Kimi provider.
fn kimi_account_of(kimi: &Value) -> codebot_providers::kimi::KimiAccount {
    let env = kimi
        .get("agentEnvironment")
        .and_then(Value::as_object)
        .map(|env| env.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned()))).collect())
        .unwrap_or_default();
    let flag = |key: &str| kimi.get(key).and_then(Value::as_bool).unwrap_or(false);
    codebot_providers::kimi::KimiAccount::new(flag("python"), flag("signInCheck"), env)
}

/// `opencode: {agentEnvironment, apiKey}` of `open`: the built-in OpenCode provider's account readers.
fn opencode_account_of(opencode: &Value) -> codebot_providers::opencode_usage::OpenCodeAccount {
    let env = opencode
        .get("agentEnvironment")
        .and_then(Value::as_object)
        .map(|env| env.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned()))).collect())
        .unwrap_or_default();
    let key = opencode.get("apiKey").and_then(Value::as_str).map(str::to_owned);
    codebot_providers::opencode_usage::OpenCodeAccount::new(env, key)
}

fn timeout_of(params: &Value, default: Duration) -> Duration {
    params.get("timeoutMs").and_then(Value::as_u64).map_or(default, Duration::from_millis)
}

fn open(params: &Value, clients: &Clients, out: &Out) -> Result<Value, Value> {
    let name = text(params, "client").to_owned();
    let env: Vec<(String, String)> = params
        .get("env")
        .and_then(Value::as_object)
        .map(|map| map.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned()))).collect())
        .unwrap_or_default();
    let timeout = timeout_of(params, Duration::from_secs(30));
    let executable = text(params, "executable").to_owned();
    let handle = match text(params, "kind") {
        "codex" => {
            let mut config = CodexConfig::new(executable);
            config.request_timeout = timeout;
            config.extra_env = env;
            config.config_overrides = params
                .get("configOverrides")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            config.launch_args = params
                .get("launchArguments")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let (client, mut events) = CodexClient::new(config);
            let (out, name) = (out.clone(), name.clone());
            tokio::spawn(async move {
                while let Some(event) = events.recv().await {
                    let line = match event {
                        Event::Notification { method, params } => {
                            json!({ "event": "notification", "client": name, "method": method, "params": params })
                        }
                        Event::Request { id, method, params, cancel } => {
                            if let Some(token) = cancel {
                                let (out, name, id) = (out.clone(), name.clone(), id.clone());
                                tokio::spawn(async move {
                                    token.cancelled().await;
                                    let _ = out.send(json!({ "event": "requestCancelled", "client": name, "id": id }));
                                });
                            }
                            json!({ "event": "request", "client": name, "id": id, "method": method, "params": params })
                        }
                        Event::Diagnostic(message) => json!({ "event": "diagnostic", "client": name, "message": message }),
                        Event::Exit { message, detail } => {
                            json!({ "event": "exit", "client": name, "message": message, "detail": detail })
                        }
                    };
                    if out.send(line).is_err() {
                        break;
                    }
                }
            });
            Handle::Codex(client)
        }
        "acp" => {
            let args = params
                .get("args")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let config = AcpConfig { executable, args, extra_env: env, label: text(params, "label").to_owned(), request_timeout: timeout, prepared: None };
            let (client, mut events) = AcpClient::new(config);
            let (out, name) = (out.clone(), name.clone());
            tokio::spawn(async move {
                while let Some(event) = events.recv().await {
                    let line = match event {
                        AcpEvent::Update { session_id, update } => {
                            json!({ "event": "update", "client": name, "sessionId": session_id, "update": update })
                        }
                        AcpEvent::Request { id, method, params } => {
                            json!({ "event": "request", "client": name, "id": id, "method": method, "params": params })
                        }
                        AcpEvent::Notification { method, params } => {
                            json!({ "event": "notification", "client": name, "method": method, "params": params })
                        }
                        AcpEvent::Diagnostic(message) => json!({ "event": "diagnostic", "client": name, "message": message }),
                        AcpEvent::Exit { message, detail } => {
                            json!({ "event": "exit", "client": name, "message": message, "detail": detail })
                        }
                    };
                    if out.send(line).is_err() {
                        break;
                    }
                }
            });
            Handle::Acp(client)
        }
        "acp-facade" => {
            let args = params
                .get("args")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let label = text(params, "label").to_owned();
            let config = AcpConfig { executable, args, extra_env: env, label: label.clone(), request_timeout: timeout, prepared: params.get("prepared").and_then(Value::as_bool) };
            let (client, events) = AcpClient::new(config);
            let options = FacadeOptions {
                discovery_cwd: text(params, "discoveryCwd").to_owned(),
                turn_stall: params.get("turnStallMs").and_then(Value::as_u64).map(Duration::from_millis),
                mcp_servers: params.get("mcpServers").and_then(Value::as_array).cloned().unwrap_or_default(),
                steer_extension: params.get("steerExtension").and_then(Value::as_bool).unwrap_or(true),
                discovery_timeout: timeout,
                provider: match text(params, "provider") {
                    "" => "acp".to_owned(),
                    provider => provider.to_owned(),
                },
                allow_no_models: params.get("allowNoModels").and_then(Value::as_bool).unwrap_or(false),
                no_models_when_signed_out: params.get("noModelsWhenSignedOut").and_then(Value::as_bool).unwrap_or(false),
                sign_in_message: text(params, "signInMessage").to_owned(),
                account: params.get("account").filter(|v| v.is_object()).cloned(),
                authenticate: Some(text(params, "authenticate")).filter(|m| !m.is_empty()).map(str::to_owned),
                record_history: params.get("recordHistory").and_then(Value::as_bool).unwrap_or(false),
                request_timeout: timeout,
                idle_release: params.get("idleReleaseMs").and_then(Value::as_u64).map(Duration::from_millis).unwrap_or(FacadeOptions::default().idle_release),
                lost_turns_command: params.get("lostTurnsCommand").and_then(run_command_of),
                kimi: params.get("kimi").filter(|kimi| kimi.is_object()).map(kimi_account_of),
                opencode: params.get("opencode").filter(|opencode| opencode.is_object()).map(opencode_account_of),
                profile_generation: params.get("profileGeneration").and_then(Value::as_bool).unwrap_or(false),
                label,
                ..FacadeOptions::default()
            };
            let (facade, mut facade_events) = AcpFacade::with_options(client.clone(), events, flavor_from_key(text(params, "flavor")), options);
            let (out, name) = (out.clone(), name.clone());
            tokio::spawn(async move {
                while let Some(event) = facade_events.recv().await {
                    let line = match event {
                        FacadeEvent::Notification(note) => {
                            json!({ "event": "notification", "client": name, "method": note.method, "params": note.params })
                        }
                        FacadeEvent::Request { id, method, params } => {
                            json!({ "event": "request", "client": name, "id": id, "method": method, "params": params })
                        }
                        FacadeEvent::RequestCancelled { id, provider_stopped_waiting } => {
                            json!({ "event": "requestCancelled", "client": name, "id": id, "providerStoppedWaiting": provider_stopped_waiting })
                        }
                        FacadeEvent::Diagnostic(message) => json!({ "event": "diagnostic", "client": name, "message": message }),
                        FacadeEvent::Exit { message, detail, by_client } => {
                            json!({ "event": "exit", "client": name, "message": message, "detail": detail, "byClient": by_client })
                        }
                    };
                    if out.send(line).is_err() {
                        break;
                    }
                }
            });
            client.start().map_err(|e| error_json(&e))?;
            clients.lock().unwrap().insert(name_key_of(params), Handle::Facade(facade));
            return Ok(Value::Null);
        }
        "pipe" => {
            let args = params
                .get("args")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let label = match text(params, "label") {
                "" => "ACP agent",
                label => label,
            };
            let (client, mut events) = PipeClient::start(executable, args, env, label.to_owned(), params.get("prepared").and_then(Value::as_bool))
                .map_err(|message| json!({ "message": message, "timeout": false, "kind": "notRunning" }))?;
            let name_key = name.clone();
            let (out, name) = (out.clone(), name.clone());
            tokio::spawn(async move {
                while let Some(event) = events.recv().await {
                    let line = match event {
                        PipeEvent::Line(line) => json!({ "event": "line", "client": name, "line": line }),
                        PipeEvent::Diagnostic(message) => json!({ "event": "diagnostic", "client": name, "message": message }),
                        PipeEvent::Exit { message, detail, code, signal } => {
                            json!({ "event": "exit", "client": name, "message": message, "detail": detail, "code": code, "signal": signal })
                        }
                    };
                    if out.send(line).is_err() {
                        break;
                    }
                }
            });
            clients.lock().unwrap().insert(name_key, Handle::Pipe(client));
            return Ok(Value::Null);
        }
        other => return Err(json!({ "message": format!("unknown provider kind {other}"), "timeout": false })),
    };
    let started = match &handle {
        Handle::Codex(c) => c.start(),
        Handle::Acp(c) => c.start(),
        Handle::Pipe(_) | Handle::Facade(_) => unreachable!("these clients return before this point"),
    };
    started.map_err(|e| error_json(&e))?;
    clients.lock().unwrap().insert(name, handle);
    Ok(Value::Null)
}

async fn close(client: Handle) {
    match client {
        Handle::Codex(c) => c.stop().await,
        Handle::Acp(c) => c.stop().await,
        Handle::Facade(c) => c.close().await,
        Handle::Pipe(c) => c.stop().await,
    }
}

async fn handle(op: &str, params: Value, clients: Clients, out: Out) -> Result<Value, Value> {
    if op == "open" {
        return open(&params, &clients, &out);
    }
    let found = clients.lock().unwrap().get(text(&params, "client")).cloned();
    let Some(client) = found else {
        return Err(json!({ "message": "No such provider client.", "timeout": false, "kind": "notRunning" }));
    };
    let e = |x: ClientError| error_json(&x);
    match (op, client) {
        ("stop" | "close", client) => {
            if op == "close" {
                close(client).await;
                clients.lock().unwrap().remove(text(&params, "client"));
            } else {
                match &client {
                    Handle::Codex(c) => c.stop().await,
                    Handle::Acp(c) => c.stop().await,
                    Handle::Facade(c) => c.stop().await,
                    Handle::Pipe(c) => c.stop().await,
                }
            }
            Ok(Value::Null)
        }
        ("request", Handle::Codex(c)) => {
            let timeout = timeout_of(&params, Duration::from_secs(30));
            c.request_with_timeout(text(&params, "method"), params["params"].clone(), timeout).await.map_err(e)
        }
        ("request", Handle::Acp(c)) => {
            let timeout = timeout_of(&params, Duration::from_secs(30));
            c.request_with_timeout(text(&params, "method"), params["params"].clone(), timeout).await.map_err(e)
        }
        ("request", Handle::Facade(f)) => {
            let timeout = params.get("timeoutMs").and_then(Value::as_u64).map(Duration::from_millis);
            f.request_with_timeout(text(&params, "method"), &params["params"], timeout).await.map_err(e)
        }
        ("respond", Handle::Facade(f)) => f.respond(text(&params, "requestId"), &params["result"]).map(|()| Value::Null).map_err(e),
        ("cancel", Handle::Facade(f)) => f.turn_interrupt(text(&params, "sessionId"), None).map(|_| Value::Null).map_err(e),
        ("notify", Handle::Codex(c)) => c.notify(text(&params, "method"), params["params"].clone()).map(|()| Value::Null).map_err(e),
        ("notify", Handle::Acp(c)) => c.notify(text(&params, "method"), params["params"].clone()).map(|()| Value::Null).map_err(e),
        ("respond", Handle::Codex(c)) => c.respond(text(&params, "requestId"), params["result"].clone()).map(|()| Value::Null).map_err(e),
        ("respond", Handle::Acp(c)) => c.respond(params["requestId"].clone(), params["result"].clone()).map(|()| Value::Null).map_err(e),
        ("respondError", Handle::Codex(c)) => c
            .respond_error(text(&params, "requestId"), params["code"].as_i64().unwrap_or(-32000), text(&params, "message"))
            .map(|()| Value::Null)
            .map_err(e),
        ("respondError", Handle::Acp(c)) => c
            .respond_error(params["requestId"].clone(), params["code"].as_i64().unwrap_or(-32000), text(&params, "message"))
            .map(|()| Value::Null)
            .map_err(e),
        ("cancel", Handle::Acp(c)) => c.cancel(text(&params, "sessionId")).map(|()| Value::Null).map_err(e),
        ("readHistory", Handle::Codex(c)) => {
            let history_id = text(&params, "historyId").to_owned();
            let stop = Arc::new(AtomicBool::new(false));
            histories().lock().unwrap().insert(history_id.clone(), stop.clone());
            let with_items = params.get("items").and_then(Value::as_str) != Some("none");
            let client_name = text(&params, "client").to_owned();
            let result = c
                .read_history(text(&params, "threadId"), with_items, &is_turn_context_block, &mut |fragment| {
                    let _ = out.send(json!({
                        "event": "history", "client": client_name, "historyId": history_id,
                        "fragment": {
                            "turnId": fragment.turn_id, "status": fragment.status, "startedAt": fragment.started_at,
                            "itemOffset": fragment.item_offset, "items": fragment.items, "complete": fragment.complete,
                        },
                    }));
                    !stop.load(Ordering::SeqCst)
                })
                .await;
            histories().lock().unwrap().remove(&history_id);
            result.map(|()| Value::Null).map_err(e)
        }
        ("historyStop", Handle::Codex(_)) => {
            if let Some(flag) = histories().lock().unwrap().get(text(&params, "historyId")) {
                flag.store(true, Ordering::SeqCst);
            }
            Ok(Value::Null)
        }
        ("releaseThread", Handle::Codex(c)) => c.release_thread(text(&params, "threadId")).await.map(|()| Value::Null).map_err(e),
        ("archiveThread", Handle::Codex(c)) => c.archive_thread(text(&params, "threadId")).await.map(|()| Value::Null).map_err(e),
        ("holdsBackgroundWork", Handle::Codex(c)) => c.holds_background_work(text(&params, "threadId")).await.map(Value::Bool).map_err(e),
        ("replaceForNextTurn", Handle::Codex(c)) => {
            let ids: Vec<String> = params["threadIds"]
                .as_array()
                .map(|l| l.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            Ok(Value::Bool(c.replace_for_next_turn(&ids).await))
        }
        ("models", Handle::Codex(c)) => models(text(&params, "provider"), |p| {
            let c = c.clone();
            async move { c.request("model/list", p).await.map_err(|x| read_error(&x)) }
        })
        .await,
        ("models", Handle::Acp(c)) => models(text(&params, "provider"), |p| {
            let c = c.clone();
            async move { c.request("model/list", p).await.map_err(|x| read_error(&x)) }
        })
        .await,
        (other, _) => Err(json!({ "message": format!("unsupported op {other} for this client"), "timeout": false })),
    }
}

fn read_error(error: &ClientError) -> ReadError {
    ReadError { message: error.to_string(), timeout: matches!(error, ClientError::Rpc(RpcError::Timeout { .. } | RpcError::TimedOut(_))) }
}

async fn models<F, Fut>(provider: &str, fetch: F) -> Result<Value, Value>
where
    F: FnMut(Value) -> Fut,
    Fut: std::future::Future<Output = Result<Value, ReadError>>,
{
    match read_models(provider, fetch).await {
        Ok(result) => Ok(json!({ "models": result.models, "listed": result.listed })),
        Err(error) => Err(json!({ "message": error.message, "timeout": error.timeout })),
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(value) = out_rx.recv().await {
            if value.is_null() {
                break;
            }
            if stdout.write_all(format!("{value}\n").as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    });
    let clients: Clients = Arc::default();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        // `JSON.stringify` can write a lone surrogate escape (text cut inside an emoji); it is read as U+FFFD.
        let Ok(mut message) = codebot_line_json::parse_value(line.as_bytes()) else { continue };
        let id = message["id"].clone();
        let op = message["op"].as_str().unwrap_or_default().to_owned();
        if op == "shutdown" {
            let _ = out_tx.send(json!({ "id": id, "result": null }));
            break;
        }
        if op == "write" {
            let pipe = match clients.lock().unwrap().get(message["client"].as_str().unwrap_or_default()) {
                Some(Handle::Pipe(pipe)) => Some(pipe.clone()),
                _ => None,
            };
            let ok = pipe.is_some_and(|pipe| pipe.write(message["line"].as_str().unwrap_or_default().to_owned()));
            if !id.is_null() {
                let _ = out_tx.send(if ok { json!({ "id": id, "result": null }) } else { json!({ "id": id, "error": { "message": "No such pipe.", "timeout": false } }) });
            }
            continue;
        }
        let params = message.take();
        if op == "open" {
            // Inline so a `write` that follows is never ahead of the open.
            let reply = match open(&params, &clients, &out_tx) {
                Ok(result) => json!({ "id": id, "result": result }),
                Err(error) => json!({ "id": id, "error": error }),
            };
            let _ = out_tx.send(reply);
            continue;
        }
        let (clients, out) = (clients.clone(), out_tx.clone());
        tokio::spawn(async move {
            let reply = match handle(&op, params, clients, out.clone()).await {
                Ok(result) => json!({ "id": id, "result": result }),
                Err(error) => json!({ "id": id, "error": error }),
            };
            let _ = out.send(reply);
        });
    }
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(15));
        std::process::exit(0);
    });
    let all: Vec<Handle> = clients.lock().unwrap().drain().map(|(_, h)| h).collect();
    let stopping: Vec<_> = all.into_iter().map(|client| tokio::spawn(close(client))).collect();
    for stop in stopping {
        let _ = stop.await;
    }
    let _ = out_tx.send(Value::Null);
    drop(out_tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
    std::process::exit(0);
}
