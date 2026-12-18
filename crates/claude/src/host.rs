use crate::agent_env;
use crate::client::{self, CanUseToolRequest, ClaudeSession, ClientError, Event, Handler, PermissionDecision};
use crate::launch::{self, Launch};
use crate::lock::{self, Platform};
use crate::process as child_process;
use crate::mcp::{SdkMcpServer, ToolDef, ToolHandler};
use crate::slash;
use crate::spawn_plan::{self, J};
use async_trait::async_trait;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{EventSink, Registry};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

type Replies = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>>;

struct Query {
    session: Arc<ClaudeSession>,
}

#[derive(Clone, Default)]
pub struct Host {
    queries: Arc<Mutex<HashMap<String, Arc<Query>>>>,
    replies: Replies,
}

/// Removes the pending reply and tells the app to abort when the question is dropped (CLI withdrew it).
struct CallbackGuard {
    id: String,
    replies: Replies,
    events: EventSink,
    done: bool,
}

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if let Ok(mut r) = self.replies.lock() {
            r.remove(&self.id);
        }
        // try_send style: the sink is async, so use a detached task owned by the runtime.
        let (events, id) = (self.events.clone(), self.id.clone());
        tokio::spawn(async move {
            events.emit("claude:callback.cancel", json!({ "callbackId": id })).await;
        });
    }
}

#[derive(Clone)]
struct Forwarder {
    query_id: String,
    host: Host,
    events: EventSink,
    /// In-process MCP servers whose JSON-RPC traffic goes to the app untouched (`mcpForward`).
    forward_servers: Arc<Vec<String>>,
}

impl Forwarder {
    async fn ask(&self, kind: &str, payload: Value) -> Result<Value, String> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let (tx, rx) = oneshot::channel();
        self.host.replies.lock().map_err(|_| "host poisoned".to_string())?.insert(id.clone(), tx);
        let mut guard = CallbackGuard { id: id.clone(), replies: self.host.replies.clone(), events: self.events.clone(), done: false };
        let sent = self
            .events
            .emit("claude:callback", json!({"queryId": self.query_id, "callbackId": id, "kind": kind, "payload": payload}))
            .await;
        if !sent {
            return Err("the app connection is closed".into());
        }
        let answer = rx.await.map_err(|_| "the app did not answer".to_string())?;
        guard.done = true;
        answer
    }
}

#[async_trait]
impl Handler for Forwarder {
    async fn can_use_tool(&self, req: CanUseToolRequest) -> PermissionDecision {
        // Not used: `can_use_tool_raw` is overridden.
        PermissionDecision::Deny { message: format!("no permission handler for {}", req.tool_name), interrupt: false }
    }

    async fn can_use_tool_raw(&self, req: CanUseToolRequest) -> Value {
        match self.ask("can_use_tool", req.raw.clone()).await {
            Ok(mut v) => {
                if v.get("behavior").and_then(Value::as_str) == Some("allow") && v.get("updatedInput").is_none() {
                    v["updatedInput"] = req.input.clone();
                }
                if v.get("toolUseID").is_none() {
                    v["toolUseID"] = json!(req.tool_use_id);
                }
                v
            }
            Err(error) => json!({"behavior": "deny", "message": error, "toolUseID": req.tool_use_id}),
        }
    }

    async fn hook(&self, callback_id: &str, input: Value) -> Value {
        match self.ask("hook_callback", json!({"callbackId": callback_id, "input": input})).await {
            Ok(v) if v.is_object() => v,
            _ => json!({}),
        }
    }

    async fn elicitation(&self, request: Value) -> Value {
        self.ask("elicitation", request).await.unwrap_or_else(|_| json!({"action": "cancel"}))
    }

    async fn mcp_message(&self, server: &str, message: &Value) -> Option<Value> {
        if !self.forward_servers.iter().any(|s| s == server) {
            return None;
        }
        Some(
            self.ask("mcp_message", json!({"server": server, "message": message}))
                .await
                .unwrap_or_else(|e| json!({"jsonrpc": "2.0", "id": message.get("id").cloned().unwrap_or(json!(0)), "error": {"code": -32603, "message": e}})),
        )
    }
}

struct ForwardTool {
    server: String,
    forwarder: Forwarder,
}

#[async_trait]
impl ToolHandler for ForwardTool {
    async fn call(&self, tool: &str, arguments: Value) -> Result<Value, String> {
        self.forwarder.ask("mcp_tool", json!({"server": self.server, "tool": tool, "arguments": arguments})).await
    }
}

fn rpc(message: impl Into<String>) -> RpcError {
    RpcError::internal(message)
}

fn param_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, RpcError> {
    params.get(key).and_then(Value::as_str).ok_or_else(|| RpcError::invalid_params(format!("{key} must be a string")))
}

fn env_pairs(value: Option<&Value>) -> Vec<(String, String)> {
    match value.and_then(Value::as_object) {
        Some(o) => o.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect(),
        None => std::env::vars().collect(),
    }
}

fn plan_json(plan: &spawn_plan::SpawnPlan) -> Value {
    json!({
        "command": plan.command,
        "args": plan.args,
        "cwd": plan.cwd,
        "env": agent_env::env_to_json(&plan.env),
        "initialize": plan.initialize,
        "sdkMcpServers": plan.sdk_mcp_servers,
    })
}

fn make_plan(params: &Value) -> Result<spawn_plan::SpawnPlan, RpcError> {
    // `optionsJson` keeps the key order of the JS object (it shows up in the command line); `options` is the fallback.
    let text = match params.get("optionsJson").and_then(Value::as_str) {
        Some(text) => text.to_string(),
        None => params.get("options").ok_or_else(|| RpcError::invalid_params("optionsJson is missing"))?.to_string(),
    };
    let options = J::parse(&text).map_err(|e| RpcError::invalid_params(e.to_string()))?;
    spawn_plan::plan(&options, &env_pairs(params.get("processEnv"))).map_err(RpcError::invalid_params)
}

impl Host {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn close_all(&self) {
        let queries: Vec<Arc<Query>> = self.queries.lock().map(|mut q| q.drain().map(|(_, v)| v).collect()).unwrap_or_default();
        let stops: Vec<_> = queries.into_iter().map(|q| tokio::spawn(async move { q.session.shutdown().await })).collect();
        for stop in stops {
            let _ = stop.await;
        }
    }

    fn query(&self, params: &Value) -> Result<Arc<Query>, RpcError> {
        let id = param_str(params, "queryId")?;
        self.queries.lock().map_err(|_| rpc("host poisoned"))?.get(id).cloned().ok_or_else(|| rpc(format!("no query {id}")))
    }

    pub fn register(&self, registry: &mut Registry) {
        registry.register("claude:plan", |call| async move { Ok(plan_json(&make_plan(&call.params)?)) });
        registry.register("claude:agentEnvironment", |call| async move { Ok(agent_env::agent_environment_json(&call.params)) });
        registry.register("claude:queryEnvironment", |call| async move { Ok(agent_env::query_environment_json(&call.params)) });
        registry.register("claude:lockSandbox", |call| async move { lock::sandbox_json(&call.params).map_err(RpcError::invalid_params) });
        registry.register("claude:launch", |call| async move { launch_json(&call.params) });
        registry.register("claude:customListing", |call| async move { on_blocking_thread(move || custom_listing_json(&call.params)).await });
        registry.register("claude:sessions.list", |call| async move { on_blocking_thread(move || sessions_json(&call.params)).await });

        let host = self.clone();
        registry.register("claude:query.start", move |call| {
            let host = host.clone();
            async move { host.start(call.params, call.events).await }
        });
        let host = self.clone();
        registry.register("claude:query.send", move |call| {
            let host = host.clone();
            async move {
                let q = host.query(&call.params)?;
                let message = call.params.get("message").ok_or_else(|| RpcError::invalid_params("message is missing"))?;
                q.session.send_raw(message).map_err(|e| rpc(e.to_string()))?;
                Ok(json!({}))
            }
        });
        let host = self.clone();
        registry.register("claude:query.control", move |call| {
            let host = host.clone();
            async move {
                let q = host.query(&call.params)?;
                let request = call.params.get("request").cloned().ok_or_else(|| RpcError::invalid_params("request is missing"))?;
                let secs = call.params.get("timeoutSeconds").and_then(Value::as_u64).unwrap_or(60);
                q.session.request_value(request, Duration::from_secs(secs)).await.map_err(|e| rpc(e.to_string()))
            }
        });
        let host = self.clone();
        registry.register("claude:query.endInput", move |call| {
            let host = host.clone();
            async move {
                host.query(&call.params)?.session.end_input();
                Ok(json!({}))
            }
        });
        let host = self.clone();
        registry.register("claude:query.close", move |call| {
            let host = host.clone();
            async move {
                let id = param_str(&call.params, "queryId")?.to_string();
                let q = host.queries.lock().map_err(|_| rpc("host poisoned"))?.remove(&id);
                if let Some(q) = q {
                    q.session.close().await;
                }
                Ok(json!({}))
            }
        });
        let host = self.clone();
        registry.register("claude:callback.reply", move |call| {
            let host = host.clone();
            async move {
                let id = param_str(&call.params, "callbackId")?;
                let sender = host.replies.lock().map_err(|_| rpc("host poisoned"))?.remove(id);
                let answer = match call.params.get("error").and_then(Value::as_str) {
                    Some(e) => Err(e.to_string()),
                    None => Ok(call.params.get("result").cloned().unwrap_or(Value::Null)),
                };
                Ok(json!({"delivered": sender.is_some_and(|s| s.send(answer).is_ok())}))
            }
        });
    }

    async fn start(&self, params: Value, events: EventSink) -> Result<Value, RpcError> {
        let query_id = param_str(&params, "queryId")?.to_string();
        let plan = make_plan(&params)?;
        let forward_servers: Vec<String> = params
            .get("mcpForward")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let forwarder = Forwarder { query_id: query_id.clone(), host: self.clone(), events: events.clone(), forward_servers: Arc::new(forward_servers) };
        let servers = mcp_servers(&params, &forwarder);
        let strict = params.get("strict").and_then(Value::as_bool).unwrap_or(false);
        let launch = Launch::from_params(params.get("launch")).map_err(RpcError::invalid_params)?;
        // A setup file that is only in the cloud blocks the CLI's start: fail at once and name the folder.
        if let Err(text) = crate::cloud_config::check_plan(&plan).await {
            return Err(rpc(text));
        }
        let process = client::plan_process(&plan, &launch);
        let spawn = json!({"command": process.command, "args": process.args});
        let mut session = match ClaudeSession::start_plan(&plan, process.clone(), servers, strict, Arc::new(forwarder), None).await {
            Ok(session) => session,
            Err(ClientError::Spawn(error)) => return Err(spawn_error(&plan, &process.command, &error)),
            Err(ClientError::Exited(exit, stderr)) => return Err(early_exit_error(&exit, stderr)),
            Err(error) => return Err(rpc(error.to_string())),
        };
        let mut stream = session.take_events();
        let init = session.init_response.clone();
        let stderr_tail = session.stderr_tail.clone();
        let query = Arc::new(Query { session: Arc::new(session) });
        self.queries.lock().map_err(|_| rpc("host poisoned"))?.insert(query_id.clone(), query);
        let host = self.clone();
        tokio::spawn(async move {
            while let Some(event) = stream.recv().await {
                let ok = match event {
                    Event::Message(message) => events.emit("claude:message", json!({"queryId": query_id, "message": message})).await,
                    Event::ProtocolError(message) => events.emit("claude:diagnostic", json!({"queryId": query_id, "message": message})).await,
                    Event::VersionUnverified(version) => {
                        events
                            .emit("claude:diagnostic", json!({"queryId": query_id, "message": format!("Claude CLI {version} is not verified"), "version": version}))
                            .await
                    }
                    Event::Exited(exit) => {
                        let stderr = stderr_tail.lock().map(|tail| tail.text()).unwrap_or_default();
                        let removed = host.queries.lock().ok().and_then(|mut q| q.remove(&query_id));
                        drop(removed);
                        events
                            .emit("claude:exit", json!({"queryId": query_id, "code": exit.code, "signal": exit.signal, "stderr": stderr}))
                            .await;
                        break;
                    }
                    Event::Control(_) | Event::ControlCancelled(_) => true,
                };
                if !ok {
                    break;
                }
            }
        });
        Ok(json!({"initialize": init, "plan": {"command": plan.command, "args": plan.args}, "spawn": spawn}))
    }
}

async fn on_blocking_thread(work: impl FnOnce() -> Result<Value, RpcError> + Send + 'static) -> Result<Value, RpcError> {
    tokio::task::spawn_blocking(work).await.map_err(|error| rpc(error.to_string()))?
}

fn custom_listing_json(params: &Value) -> Result<Value, RpcError> {
    let cwd = param_str(params, "cwd")?;
    let config = param_str(params, "configDirectory")?;
    let flag = |name: &str| params.get(name).and_then(Value::as_bool) == Some(true);
    let order = slash::NameOrder::new(params.get("locale").and_then(Value::as_str));
    Ok(slash::claude_custom_listing(Path::new(cwd), Path::new(config), flag("workspaceOnly"), flag("userSetup"), flag("plugins"), &order))
}

fn sessions_json(params: &Value) -> Result<Value, RpcError> {
    let cwd = param_str(params, "cwd")?;
    let config = param_str(params, "configDirectory")?;
    let limit = params.get("limit").and_then(Value::as_f64).unwrap_or(50.0);
    let sdk = match params.get("sdk").filter(|sdk| sdk.is_object()) {
        Some(sdk) => slash::SdkSessions::new(
            sdk.get("configDir").and_then(Value::as_str),
            sdk.get("home").and_then(Value::as_str).unwrap_or_default(),
            sdk.get("projectDirName").and_then(Value::as_str),
        ),
        None => slash::SdkSessions::from_env(),
    };
    Ok(json!(slash::list_claude_sessions(cwd, config, limit, &sdk)))
}

fn launch_json(params: &Value) -> Result<Value, RpcError> {
    let plan = make_plan(params)?;
    let launch = Launch::from_params(params.get("launch")).map_err(RpcError::invalid_params)?;
    let platform = match params.get("platform").and_then(Value::as_str) {
        Some(name) => Platform::parse(name).ok_or_else(|| RpcError::invalid_params(format!("unknown platform {name}")))?,
        None => Platform::current(),
    };
    let comspec = match params.get("comspec") {
        Some(value) => value.as_str().map(str::to_string),
        None => client::comspec(),
    };
    Ok(launch::process_command(&plan, &launch, platform, comspec.as_deref()).to_json())
}

fn early_exit_error(exit: &child_process::ProcessExit, stderr: String) -> RpcError {
    let mut failure = rpc(match (&exit.code, &exit.signal) {
        (Some(code), _) => format!("Claude Code process exited with code {code}"),
        (None, Some(signal)) => format!("Claude Code process terminated by signal {signal}"),
        (None, None) => "Claude Code process exited".to_string(),
    });
    failure.data = Some(json!({"exit": {"code": exit.code, "signal": exit.signal, "stderr": stderr}}));
    failure
}

fn spawn_error(plan: &spawn_plan::SpawnPlan, command: &str, error: &std::io::Error) -> RpcError {
    if codebot_runtime::folder_access::is_blocked_folder_text(&error.to_string()) {
        return rpc(error.to_string());
    }
    let code = child_process::errno_name(error);
    let mut failure = rpc(format!("spawn {command} {code}"));
    failure.data = Some(json!({
        "spawnError": {
            "code": code,
            "syscall": format!("spawn {command}"),
            "path": command,
            "executable": plan.executable,
            "native": plan.native,
        }
    }));
    failure
}

fn mcp_servers(params: &Value, forwarder: &Forwarder) -> Vec<SdkMcpServer> {
    params
        .get("mcpServers")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|s| {
                    let name = s.get("name")?.as_str()?.to_string();
                    let tools = s
                        .get("tools")
                        .and_then(Value::as_array)
                        .map(|t| {
                            t.iter()
                                .filter_map(|t| {
                                    Some(ToolDef {
                                        name: t.get("name")?.as_str()?.to_string(),
                                        description: t.get("description").and_then(Value::as_str).unwrap_or("").to_string(),
                                        input_schema: t.get("inputSchema").cloned().unwrap_or_else(|| json!({"type": "object"})),
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(SdkMcpServer {
                        version: s.get("version").and_then(Value::as_str).unwrap_or("1.0.0").to_string(),
                        handler: Arc::new(ForwardTool { server: name.clone(), forwarder: forwarder.clone() }),
                        name,
                        tools,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}
