//! The `customAgents` channels (src/main/ipc/custom-agent-handlers.ts) and the changes that they run
//! (src/main/custom-agent-changes.ts) on the one `custom-agents.json` store of the app (`CustomAgentStore` of
//! `codebot_services::custom_agents`).
//!
//! `list`, `save` and `delete` are scoped: another server answers them over its admin API when it has
//! `custom-agents-v1`. `check` starts the agent once (`check::check_acp_agent`); `usage` asks the agent service.
pub mod check;
pub mod command;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use codebot_app_services::servers::LOCAL_SERVER_ID;
use codebot_app_services::{AppServices, Persist, RemoteRequestInit, ServiceError};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use codebot_services::Cipher;
use codebot_services::custom_agents::{
    self as store, CheckInput, CustomAgentStore, SaveInput, assert_agent_args, assert_windows_script_args,
    is_custom_agent_env_name, is_custom_agent_id, is_custom_agent_usage_prompt, is_new_custom_agent_id,
};
use serde_json::{Value, json};

use crate::error::{ChannelError, Outcome};
use crate::js::is_bounded_string;
use crate::scope;

/// `IPC_ENDPOINTS.customAgents`.
pub const METHODS: [&str; 5] =
    ["custom-agents:list", "custom-agents:save", "custom-agents:delete", "custom-agents:check", "custom-agents:usage"];
/// The scoped channels of [`METHODS`].
pub const SCOPED: [&str; 3] = ["custom-agents:list", "custom-agents:save", "custom-agents:delete"];
/// `CUSTOM_AGENTS_CAPABILITY` (team-protocol/custom-agents-v1.ts).
pub const CUSTOM_AGENTS_CAPABILITY: &str = "custom-agents-v1";

pub mod text {
    /// `error.provider.customAgentsUnavailable`.
    pub const UNAVAILABLE: &str = "Custom agents do not work on a joined server yet. Change them on the computer that runs the server.";
    /// `error.provider.customAgentNotFound` with `{command}`.
    pub fn not_found(command: &str) -> String {
        format!("CodeBot cannot find {command}. Enter the full path of the command.")
    }
}

/// The file that runs for a command (`resolveAgentCommand`), `None` when there is none.
pub type Resolve = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
/// `agentLaunchPath()`.
pub type LaunchPath = Arc<dyn Fn() -> Option<String> + Send + Sync>;

pub struct CustomAgentsOptions {
    /// `<userData>/custom-agents.json`.
    pub path: PathBuf,
    /// The secret cipher (`safeStorageCipher("error.app.secretStorageUnavailable")`).
    pub cipher: Box<dyn Cipher>,
    pub services: AppServices,
    pub resolve: Resolve,
    pub launch_path: LaunchPath,
    /// How long the check waits for the agent's `initialize` answer (`AGENT_CHECK_TIMEOUT_MS`).
    pub check_timeout: Duration,
}

impl CustomAgentsOptions {
    /// The options of the app: the real command lookup and the login shell's `PATH`.
    pub fn app(user_data: &std::path::Path, cipher: Box<dyn Cipher>, services: AppServices) -> Self {
        Self {
            path: user_data.join(store::CUSTOM_AGENTS_FILE),
            cipher,
            services,
            resolve: Arc::new(|command| command::resolve_agent_command(command).ok().flatten()),
            launch_path: Arc::new(command::agent_launch_path),
            check_timeout: check::CHECK_TIMEOUT,
        }
    }
}

/// The custom agents of the app: the store (`CustomAgentStore`) and its changes (`createCustomAgentChanges`).
pub struct CustomAgents {
    store: Arc<Mutex<CustomAgentStore>>,
    services: AppServices,
    resolve: Resolve,
    launch_path: LaunchPath,
    check_timeout: Duration,
    /// `gate`: one save or remove at a time.
    gate: tokio::sync::Mutex<()>,
    /// `checks`: one check at a time.
    checks: tokio::sync::Mutex<()>,
}

/// Runs blocking work (the store file, the login shell) on a blocking thread.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

/// Runs a change to its end even when the caller stops waiting (`Effect.uninterruptible`).
async fn to_the_end<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> T {
    match tokio::spawn(work).await {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

/// A store error: the thrown `Error` of the TypeScript store.
fn store_error(error: codebot_services::ServiceError) -> ChannelError {
    ChannelError::plain(error.message)
}

fn service_error(error: ServiceError) -> ChannelError {
    ChannelError { message: error.message, reference: error.reference }
}

impl CustomAgents {
    /// The store, loaded (`customAgents.load()`): a missing file is no agent; a file that cannot be read makes the
    /// store read-only.
    pub fn new(options: CustomAgentsOptions) -> Arc<Self> {
        let mut agents = CustomAgentStore::new(options.path, options.cipher, Box::new(|_| None));
        if let Err(error) = agents.load() {
            tracing::error!(error = %error.message, "The custom agents could not be loaded.");
        }
        register_saved_values(&agents);
        Arc::new(Self {
            store: Arc::new(Mutex::new(agents)),
            services: options.services,
            resolve: options.resolve,
            launch_path: options.launch_path,
            check_timeout: options.check_timeout,
            gate: tokio::sync::Mutex::new(()),
            checks: tokio::sync::Mutex::new(()),
        })
    }

    /// The store: `configs()` gives what the agent service starts (it holds secret values; never log it).
    pub fn store(&self) -> Arc<Mutex<CustomAgentStore>> {
        Arc::clone(&self.store)
    }

    fn summaries(&self) -> Vec<Value> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner).list()
    }

    /// `customAgents.list()`: the summaries, each with the file that its command runs (`resolvedCommand`).
    pub async fn list(&self) -> Vec<Value> {
        let mut agents = self.summaries();
        let resolve = Arc::clone(&self.resolve);
        blocking(move || {
            for agent in &mut agents {
                let command = agent["command"].as_str().unwrap_or_default().to_owned();
                agent["resolvedCommand"] = resolve(&command).map_or(Value::Null, Value::String);
            }
            agents
        })
        .await
    }

    /// `changes.usage()`.
    pub async fn usage(&self) -> Outcome<Value> {
        self.services.agents().custom_agent_usage().await.map(Value::from).map_err(service_error)
    }

    /// The new list and the restart of the agents (`CustomAgentResult`).
    async fn result(&self) -> Outcome<Value> {
        let agents = self.list().await;
        let restart = self.services.agents().reload_custom_agents().await.map_err(service_error)?;
        Ok(json!({ "agents": agents, "restart": restart }))
    }

    /// The `save` of `createCustomAgentChanges`, inside the gate.
    async fn save_now(&self, input: SaveInput) -> Outcome<Value> {
        let known = self.summaries().iter().any(|agent| agent["id"] == input.id.as_str());
        if !is_new_custom_agent_id(&input.id) && !known {
            return Err(ChannelError::plain(store::text::ID_INVALID));
        }
        assert_agent_args(&input.args).map_err(store_error)?;
        // `registerSecretValues(input.env values)` before the write, then every value the store keeps for the agent.
        codebot_runtime::redaction::register_secret_values(
            input.env.iter().filter_map(|entry| entry.value.as_deref()),
            false,
        );
        let agents = Arc::clone(&self.store);
        let persist: Persist = Box::pin(async move {
            blocking(move || {
                let mut store = agents.lock().unwrap_or_else(PoisonError::into_inner);
                let saved = store.save(&input);
                register_saved_values(&store);
                saved
            })
                .await
                .map(|()| Value::Null)
                .map_err(|error| {
                    let thrown = ChannelError::plain(error.message);
                    ServiceError { message: thrown.message, reference: thrown.reference }
                })
        });
        self.services.agents().save_custom_agent(persist).await.map_err(service_error)?;
        self.result().await
    }

    /// `changes.save(input)`.
    pub async fn save(self: &Arc<Self>, input: SaveInput) -> Outcome<Value> {
        let this = Arc::clone(self);
        to_the_end(async move {
            let _gate = this.gate.lock().await;
            this.save_now(input).await
        })
        .await
    }

    /// `changes.saveIfUnchanged(input, expected)`: the save of an installed registry agent, refused when the saved
    /// agent's command or arguments changed since `expected` (a summary, or `None`) was read.
    pub async fn save_if_unchanged(self: &Arc<Self>, input: SaveInput, expected: Option<Value>) -> Outcome<Value> {
        let this = Arc::clone(self);
        to_the_end(async move {
            let _gate = this.gate.lock().await;
            let current = this.summaries().into_iter().find(|agent| agent["id"] == input.id.as_str());
            let changed = current.is_none() != expected.is_none()
                || matches!((&current, &expected), (Some(current), Some(expected))
                    if current["command"] != expected["command"] || current["args"] != expected["args"]);
            if changed {
                return Err(ChannelError::plain(store::text::BINDING_CHANGED));
            }
            let mut next = input.clone();
            if let Some(current) = current {
                let names: Vec<String> = current["envNames"]
                    .as_array()
                    .map(|names| names.iter().filter_map(|name| name.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default();
                next.env = input.env.iter().filter(|entry| !names.contains(&entry.name)).cloned().collect();
                next.env.extend(names.into_iter().map(|name| store::EnvInput { name, value: None }));
                next.name = current["name"].as_str().unwrap_or_default().to_owned();
                next.usage_prompt = current["usagePrompt"].as_str().map(str::to_owned);
            }
            this.save_now(next).await
        })
        .await
    }

    /// `changes.remove(id)`.
    pub async fn remove(self: &Arc<Self>, id: String) -> Outcome<Value> {
        let this = Arc::clone(self);
        to_the_end(async move {
            let _gate = this.gate.lock().await;
            this.store.lock().unwrap_or_else(PoisonError::into_inner).assert_writable().map_err(store_error)?;
            if !this.summaries().iter().any(|agent| agent["id"] == id.as_str()) {
                return Err(ChannelError::plain(store::text::NOT_SAVED));
            }
            let agents = Arc::clone(&this.store);
            let removed = id.clone();
            let persist: Persist = Box::pin(async move {
                blocking(move || agents.lock().unwrap_or_else(PoisonError::into_inner).remove(&removed))
                    .await
                    .map(|()| Value::Null)
                    .map_err(|error| {
                        let thrown = ChannelError::plain(error.message);
                        ServiceError { message: thrown.message, reference: thrown.reference }
                    })
            });
            this.services.agents().remove_custom_agent(&id, persist).await.map_err(service_error)?;
            this.result().await
        })
        .await
    }

    /// `changes.check(input)`, one at a time (the `checks` semaphore of the handlers).
    pub async fn check(self: &Arc<Self>, input: CheckInput) -> Outcome<Value> {
        let this = Arc::clone(self);
        to_the_end(async move {
            let _check = this.checks.lock().await;
            assert_agent_args(&input.args).map_err(store_error)?;
            let env = this
                .store
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .check_env(&input.env, input.saved_agent_id.as_deref())
                .map_err(store_error)?;
            let (resolve, command) = (Arc::clone(&this.resolve), input.command.clone());
            let Some(executable) = blocking(move || resolve(&command)).await else {
                return Err(ChannelError::plain(text::not_found(&input.command)));
            };
            assert_windows_script_args(&executable, &input.args, command::node_platform()).map_err(store_error)?;
            let launch_path = Arc::clone(&this.launch_path);
            let path = blocking(move || launch_path()).await;
            check::check_acp_agent(check::CheckTarget {
                executable,
                args: input.args,
                env,
                path,
                timeout: this.check_timeout,
                list_models: true,
            })
            .await
        })
        .await
    }
}

/// RP-017: every environment value the store holds is a known secret for the log and text redaction, as
/// `CustomAgentStore` registers them (`registerSecretValue(s)` at load, at save and when it opens the sealed values).
fn register_saved_values(store: &CustomAgentStore) {
    let configs = store.configs();
    let values = configs
        .iter()
        .filter_map(|config| config["env"].as_array())
        .flatten()
        .filter_map(|entry| entry["value"].as_str());
    codebot_runtime::redaction::register_secret_values(values, false);
}

// ---- the remote answers (`decodeRemoteCustomAgents`, `decodeRemoteCustomAgentResult`) -------------------------------

fn is_strings(value: Option<&Value>, count: usize, item: impl Fn(&Value) -> bool) -> bool {
    value.and_then(Value::as_array).is_some_and(|list| list.len() <= count && list.iter().all(item))
}

/// `isCustomAgentSummary(value)`.
pub fn is_custom_agent_summary(value: &Value) -> bool {
    let Some(object) = value.as_object() else { return false };
    !object.contains_key("env")
        && !object.contains_key("secret")
        && !object.contains_key("value")
        && object.get("id").and_then(Value::as_str).is_some_and(is_custom_agent_id)
        && is_bounded_string(object.get("name"), store::AGENT_NAME_LIMIT)
        && is_bounded_string(object.get("command"), store::LIMIT_COMMAND)
        && is_strings(object.get("args"), store::LIMIT_ARGS, |arg| is_bounded_string(Some(arg), store::LIMIT_ARG))
        && is_strings(object.get("envNames"), store::LIMIT_ENV, |name| {
            name.as_str().is_some_and(is_custom_agent_env_name)
        })
        && match object.get("usagePrompt") {
            None | Some(Value::Null) => true,
            Some(Value::String(prompt)) => is_custom_agent_usage_prompt(prompt),
            Some(_) => false,
        }
        && (matches!(object.get("resolvedCommand"), Some(Value::Null))
            || is_bounded_string(object.get("resolvedCommand"), store::LIMIT_COMMAND))
}

fn decode_list(value: &Value) -> Result<Value, String> {
    match value.as_array() {
        Some(list) if list.iter().all(is_custom_agent_summary) => Ok(value.clone()),
        _ => Err("Invalid custom agent list.".to_owned()),
    }
}

/// `isCustomAgentResult(value)`.
pub fn is_custom_agent_result(value: &Value) -> bool {
    value.as_object().is_some_and(|object| {
        is_strings(object.get("agents"), store::LIMIT_AGENTS, is_custom_agent_summary)
            && crate::js::is_one_of(&["restarted", "skipped-busy", "not-running"], object.get("restart"))
    })
}

fn decode_result(value: &Value) -> Result<Value, String> {
    if is_custom_agent_result(value) { Ok(value.clone()) } else { Err("Invalid custom agent response.".to_owned()) }
}

// ---- the channels --------------------------------------------------------------------------------------------------

/// Registers the channels of [`METHODS`] (`customAgentIpcHandlers`).
pub fn register(registry: &mut Registry, agents: &Arc<CustomAgents>) {
    for method in METHODS {
        let agents = Arc::clone(agents);
        registry.register(method, move |request| {
            let agents = Arc::clone(&agents);
            async move { call(&agents, &request.method, request.params).await.map_err(RpcError::from) }
        });
    }
}

/// `remote(serverId, path, body, decoder)`: a POST to the server's admin API, only when it has the custom agents.
async fn remote(
    agents: &CustomAgents,
    server_id: &str,
    path: &str,
    body: Value,
    decoder: codebot_app_services::Decoder,
) -> Outcome<Value> {
    let servers = agents.services.servers();
    if !servers.supports_capability(server_id, CUSTOM_AGENTS_CAPABILITY).await {
        return Err(ChannelError::plain(text::UNAVAILABLE));
    }
    servers.request_decoded(server_id, path, RemoteRequestInit::post(body), decoder).await.map_err(service_error)
}

/// One `customAgents` channel call, as `customAgentIpcHandlers` answers it.
pub async fn call(agents: &Arc<CustomAgents>, method: &str, params: Value) -> Outcome<Value> {
    let platform = command::node_platform();
    match method {
        "custom-agents:usage" => agents.usage().await,
        "custom-agents:check" => {
            let input = store::parse_check(&params, platform).map_err(store_error)?;
            agents.check(input).await
        }
        "custom-agents:list" | "custom-agents:save" | "custom-agents:delete" => {
            let (server_id, payload) = scope::parse(&params)?;
            let payload = payload.cloned().unwrap_or(Value::Null);
            let local = server_id == LOCAL_SERVER_ID;
            match method {
                "custom-agents:list" if local => Ok(Value::from(agents.list().await)),
                "custom-agents:list" => remote(agents, server_id, "/v1/admin/custom-agents/list", json!({}), decode_list).await,
                "custom-agents:save" => {
                    let input = store::parse_save(&payload, platform).map_err(store_error)?;
                    if local {
                        return agents.save(input).await;
                    }
                    let body = serde_json::to_value(&input).map_err(|error| ChannelError::plain(error.to_string()))?;
                    remote(agents, server_id, "/v1/admin/custom-agents/save", body, decode_result).await
                }
                _ => {
                    let id = store::parse_delete(&payload).map_err(store_error)?;
                    if local {
                        return agents.remove(id).await;
                    }
                    remote(agents, server_id, "/v1/admin/custom-agents/delete", json!({ "id": id }), decode_result).await
                }
            }
        }
        _ => Err(ChannelError::plain(format!("Unknown custom agent channel {method}."))),
    }
}
