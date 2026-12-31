//! [`RuntimeClient`] on the Rust ACP facade (`codebot_providers::acp_facade::AcpFacade`): the Rust side of TS
//! `RustAcpFacadeClient` (`src/main/rust-bridge/providers.ts`), with the facade in this process instead of in
//! `provider-host`. The facade serves the app's Codex-shaped protocol (`initialize`, `account/read`,
//! `account/rateLimits/read`, `model/list`, `thread/start|resume|read`, `turn/start|steer|interrupt`, the session
//! settings, `codebot/*`); this adapter starts and stops it, forwards requests and answers, maps its events and
//! errors, and keeps what the TS adapter keeps (open threads, the active turn of each thread, image input, reopening).
//!
//! [`facade_spec`] is the gate of `createRustAcpFacadeClient` plus the `acpClient` switch of `provider-drivers.ts`. The
//! custom agents (`acp`) come from [`super::custom_agents_client`].
//!
//! The app's tools reach the agent through the CodeBot MCP bridge (`#prepare`, [`super::mcp_bridge`]): each thread with
//! dynamic tools gets a bridge session, its servers go to the facade as `codebotBridgeServers`, and each tool call
//! comes to the app as an `item/tool/call` server request (`#callTool`, `#toolRequests`).
//!
//! The user's MCP servers of each thread go to the facade as `codebotMcpServers` (relayed over HTTP for the flavors
//! that need it), and the finished turns go to the app's history store (`codebot/historyTurn`).
//!
//! A Workspace only agent's own process starts confined (`confine`, [`super::confinement`]), and the MCP servers that a
//! flavor loads itself keep their names (`ownMcpServerNames`).
//!
//! Not here: the private temp folder of the Antigravity CLI on Windows.
//!
//! Owner: AGENT-PROV.
use super::client::{ClientFailure, ClientProcess, RequestOptions, RuntimeClient, RuntimeEvent};
use super::mcp_bridge::{ActiveTurn, BridgeCall, BridgeSession, CallSignal, McpBridge, ToolCaller, ToolNamespace};
use super::confinement::{Env, ProcessConfinement, StatePaths, confine_spawn_target};
use super::{McpServerSource, ProviderContext, ProviderHistory, antigravity, cli};
use codebot_providers::process::{Platform, SpawnTarget, cli_spawn_target};
use codebot_mcp::stdio_relay::{RelayTimings, StdioMcpLaunch, StdioMcpRelay};
use crate::texts::{Param, text, text_with};
use async_trait::async_trait;
use codebot_providers::acp::{AcpClient, AcpConfig};
use codebot_providers::acp_facade::{AcpFacade, FacadeEvent, FacadeOptions, MCP_SERVER_FAILED_METHOD, ToolLists};
use codebot_providers::acp_flavor::{Flavor, OPENCODE_INTERNAL_FAILURE, flavor_flag, flavor_from_key, flavor_value};
use codebot_providers::acp_gemini::GeminiOptions;
use codebot_providers::acp_mcp::{McpForm, acp_mcp_server_name, acp_mcp_servers};
use codebot_providers::antigravity_usage::AntigravityAccount;
use codebot_providers::codex::ClientError;
use codebot_providers::cursor_usage::CursorAccount;
use codebot_providers::rpc::RpcError;
use codebot_runtime::agent_client::{Capabilities, ClientMembers, ContextCompaction};
use codebot_runtime::tool_catalog::{Gate, with_catalog_tools, with_channel_tools};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

mod cursor_servers;
mod mcp_reports;
mod session_processes;
use mcp_reports::McpReports;
pub use session_processes::client;

/// The answer of a tool request whose signal aborted (`PendingServerRequests`).
const PROVIDER_CANCELLED: &str = "The provider cancelled the request.";
/// `rejectAll` of `#closeBridge`.
const SESSION_STOPPED: &str = "ACP session stopped.";

/// `MCP_TOOL_CALL_ANSWER_MARGIN_MS`: how long before the time limit of the agent a waiting tool call gets an answer.
const ANSWER_MARGIN_MS: u64 = 15_000;

/// `ACP_PROMPT_IMAGE_FIT_BYTES`: a larger picture is made smaller before it goes into a prompt.
const PICTURE_FIT_BYTES: u64 = 1024 * 1024;

/// The ACP error code of a request that needs a sign-in.
const AUTH_REQUIRED: i64 = -32_000;

/// `KIMI_ENV` of `provider-drivers.ts`.
const KIMI_ENV: [(&str, &str); 1] = [("KIMI_CLI_NO_AUTO_UPDATE", "1")];

/// What the facade of one provider is made from (`RustAcpFacadeOptions` of TS).
#[derive(Debug, Clone)]
pub struct FacadeSpec {
    pub provider: String,
    pub label: String,
    /// The facade's flavor key (`facadeFlavorKey`).
    pub flavor: String,
    pub executable: String,
    pub args: Vec<String>,
    /// `{ ...cliPathEnvironment(cli), ...options.env, ...options.extraEnv?.() }`.
    pub env: Vec<(String, String)>,
    pub discovery_cwd: String,
    pub request_timeout: Duration,
    pub turn_stall: Option<Duration>,
    pub allow_no_models: bool,
    pub no_models_when_signed_out: bool,
    pub sign_in_message: String,
    /// The built-in Kimi account readers (`extras.kimi`).
    pub kimi: Option<KimiReaders>,
    /// `authenticate` with this method id after `initialize` when the agent lists it (Grok).
    pub authenticate: Option<String>,
    pub profile_generation: bool,
    /// The Antigravity account (`readAccount`, the saved key method, the session `_meta`).
    pub antigravity: Option<AntigravityOptions>,
    /// `toolGate()` when the client was made: the channel and catalog tools of the bridge.
    pub tool_gate: Gate,
    /// `confine`: the confined spawn of a Workspace only agent's own process.
    pub confine: Option<Confine>,
    /// `flavor.ownMcpServerNames(cwd, argv)`: the MCP servers that the agent loads from its own settings.
    pub own_mcp_server_names: Option<fn(&str, &[String]) -> Vec<String>>,
    /// The options of OpenCode, Cline and Hermes ([`super::acp_drivers`]).
    pub extras: SpecExtras,
}

/// The driver options that only some ACP providers use.
#[derive(Debug, Clone, Default)]
pub struct SpecExtras {
    /// `additionalModels` and `encodesModelIds` (Cline).
    pub additional_models: Option<codebot_providers::cline_models::ClineModels>,
    pub encodes_model_ids: bool,
    /// `requireHermesProvider`.
    pub signed_out_when_only_method: Option<String>,
    /// `flavor.lostTurns`: the agent's CLI drops a lost session (`hermes sessions discard`).
    pub lost_turns: bool,
    /// The built-in OpenCode provider.
    pub opencode: Option<OpenCodeExtras>,
    /// The OpenCode server mode (`openCodeRemoteClient`): the in-process agent of this server runs the turns
    /// ([`codebot_providers::opencode_remote`]), in place of the CLI process.
    pub opencode_remote: Option<codebot_providers::opencode_remote::Connection>,
    /// A Workspace only agent cannot use the OpenCode server: its start fails with this text.
    pub refused_start: Option<String>,
    /// The models that the first process of this agent listed ([`session_processes`]).
    pub known_models: Option<Vec<codebot_providers::acp_config::AcpModel>>,
    /// The process serves one chat ([`session_processes`]).
    pub one_chat: bool,
    /// `readRateLimits` of Cursor (`readCursorUsage`).
    pub cursor: Option<CursorAccount>,
    /// `savedKeyRefusedMessage`.
    pub key_refused_message: Option<String>,
    /// The person pays for each request of this sign-in (an API key), and not with a plan.
    pub pays_per_use: bool,
    /// `mediaGeneration`: a one-shot client that makes a picture or a video (Grok).
    pub media_generation: bool,
}

/// The OpenCode readers and the custom endpoints of the OpenCode harness.
#[derive(Clone)]
pub struct OpenCodeExtras {
    /// `context.agentEnvironment()`, read again at each request.
    pub agent_environment: Arc<dyn Fn() -> Vec<(String, String)> + Send + Sync>,
    /// `context.apiKey("opencode")` (the Go key), read again at each request.
    pub api_key: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    pub endpoints: Vec<Value>,
    /// `servesModel`: false for a model of a held-back custom endpoint.
    pub serves_model: Option<Arc<dyn Fn(&str) -> bool + Send + Sync>>,
}

impl std::fmt::Debug for OpenCodeExtras {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("OpenCodeExtras").field("endpoints", &self.endpoints.len()).finish_non_exhaustive()
    }
}

/// The `confine(target)` option of the ACP client: the target of the agent process in its confinement, and the
/// `causeLine` of the confined process.
#[derive(Clone)]
pub struct Confine(pub Arc<dyn Fn(SpawnTarget) -> Result<SpawnTarget, String> + Send + Sync>, pub Option<fn(&str) -> bool>);

impl std::fmt::Debug for Confine {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Confine")
    }
}

impl Confine {
    /// `confineSpawnTarget(target, confinement, statePaths())`, with the state paths read at each start.
    pub fn new(confinement: ProcessConfinement, state: impl Fn() -> StatePaths + Send + Sync + 'static) -> Self {
        Self(Arc::new(move |target| confine_spawn_target(target, &confinement, &state())), None)
    }

    /// `causeLine`: the first stderr line that `accepts` is the exit detail when no crash line came.
    pub fn with_cause_line(self, accepts: fn(&str) -> bool) -> Self {
        Self(self.0, Some(accepts))
    }
}

/// `extras.kimi` of the TS facade client: how the Kimi account readers run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KimiReaders {
    pub python: bool,
    pub sign_in_check: bool,
    pub agent_environment: Vec<(String, String)>,
}

/// What the Antigravity facade needs besides the common spec.
#[derive(Debug, Clone)]
pub struct AntigravityOptions {
    /// `readAccount`: the email of the token file, `None` when a saved key is used.
    pub email: Option<String>,
    /// The saved key (`authenticate` with `gemini-api-key`), the account of the usage limits and the texts of a failed
    /// sign-in.
    pub gemini: GeminiOptions,
}

/// The facade spec of `provider`, or `None` when TS would not send the provider to the facade (the `acpClient`
/// switch and the refusals of `createRustAcpFacadeClient`).
pub fn facade_spec(
    provider: &str,
    cli: &cli::CliInfo,
    request_timeout: Duration,
    context: &dyn ProviderContext,
) -> Option<FacadeSpec> {
    facade_spec_for(provider, cli, request_timeout, context, false)
}

/// The facade spec of `createClient` (`profile` false, with the agent's confinement) or of `createProfileClient`
/// (`profile` true: no agent environment, no confinement, the tool-less argv of Grok).
fn facade_spec_for(
    provider: &str,
    cli: &cli::CliInfo,
    request_timeout: Duration,
    context: &dyn ProviderContext,
    profile: bool,
) -> Option<FacadeSpec> {
    let confinement = if profile { None } else { context.confinement() };
    match provider {
        // The `kimi` driver: `acpClient(cli, timeout, { provider: "kimi", flavor: KIMI_ACP_FLAVOR, argv: ["acp"],
        // env: KIMI_ENV, extraEnv: kimiProcessEnv(cli, agentEnvironment), signInMessage, ... }, { kimi })`. The flavor
        // passes the gate (its background watch is the Kimi one; `readRateLimits` and `savedSignInCheck` come with
        // the Kimi extras).
        "kimi" => {
            let python = codebot_providers::kimi::is_python_kimi_cli(&cli.version);
            let agent_environment = if profile { Vec::new() } else { context.agent_environment() };
            let mut env = cli::cli_path_environment(cli);
            env.extend(KIMI_ENV.iter().map(|(name, value)| (name.to_string(), value.to_string())));
            // `kimiProcessEnv(cli, agentEnvironment)`: the saved region of the Python CLI, then the agent environment.
            if python {
                let seen: codebot_providers::kimi::Env = agent_environment.iter().cloned().collect();
                let region = codebot_providers::kimi::kimi_python_saved_region_env(
                    &codebot_providers::kimi::process_env_with(&seen),
                    &codebot_providers::kimi::home_directory(),
                );
                let mut region: Vec<(String, String)> = region.into_iter().collect();
                region.sort();
                env.extend(region);
            }
            env.extend(agent_environment.iter().cloned());
            Some(FacadeSpec {
                provider: "kimi".into(),
                label: super::drivers::provider_name("kimi").into(),
                flavor: "kimi".into(),
                executable: cli.executable.clone(),
                args: vec!["acp".into()],
                env,
                discovery_cwd: std::env::current_dir().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default(),
                request_timeout,
                turn_stall: None,
                allow_no_models: false,
                no_models_when_signed_out: false,
                sign_in_message: text("error.provider.kimiSignIn"),
                confine: confinement.map(|confinement| {
                    let seen = agent_environment.clone();
                    Confine::new(confinement, move || {
                        let env = Env(&seen);
                        let state =
                            if python { super::confinement::kimi_state_paths(&env) } else { super::confinement::kimi_code_state_paths(&env) };
                        for folder in &state.writable {
                            super::confinement::make_private_folder(std::path::Path::new(folder));
                        }
                        state
                    })
                }),
                kimi: Some(KimiReaders { python, sign_in_check: python, agent_environment }),
                authenticate: None,
                profile_generation: false,
                antigravity: None,
                tool_gate: context.tool_gate(),
                own_mcp_server_names: None,
                extras: SpecExtras::default(),
            })
        }
        // The `grok` driver (`GrokAgentClient`): `grok --no-auto-update --permission-mode default agent stdio`.
        "grok" => {
            let mut agent_environment = if profile { Vec::new() } else { context.agent_environment() };
            agent_environment.extend(context.account_environment());
            let mut env = cli::cli_path_environment(cli);
            env.push(("GROK_OAUTH2_REFERRER".into(), "codebot".into()));
            env.extend(grok_extra_env(&agent_environment));
            env.extend(agent_environment.iter().cloned());
            let mode: &[&str] = if profile {
                &["--tools=", "--deny", "*", "--no-subagents", "--disable-web-search"]
            } else {
                &["--permission-mode", "default"]
            };
            let args: Vec<String> =
                ["--no-auto-update"].iter().chain(mode).chain(&["agent", "stdio"]).map(|arg| arg.to_string()).collect();
            let authenticate = grok_auth_method(&agent_environment);
            Some(FacadeSpec {
                provider: "grok".into(),
                label: "Grok".into(),
                flavor: "grok".into(),
                executable: cli.executable.clone(),
                args,
                env,
                discovery_cwd: std::env::current_dir()
                    .map(|dir| dir.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                request_timeout,
                turn_stall: None,
                allow_no_models: false,
                no_models_when_signed_out: false,
                sign_in_message: text("error.provider.grokSignIn"),
                kimi: None,
                extras: SpecExtras { pays_per_use: authenticate == GROK_API_KEY_METHOD, ..SpecExtras::default() },
                authenticate: Some(authenticate),
                profile_generation: false,
                antigravity: None,
                tool_gate: context.tool_gate(),
                confine: confinement.map(|confinement| {
                    let seen = agent_environment.clone();
                    Confine::new(confinement, move || super::confinement::grok_state_paths(&Env(&seen)))
                }),
                own_mcp_server_names: None,
            })
        }
        // The `antigravity` driver: `acpClient(cli, timeout, { provider: "antigravity", flavor:
        // ANTIGRAVITY_ACP_FLAVOR, argv: antigravityArgv(env), env: ANTIGRAVITY_ENV, ...antigravityKeyOptions(...) })`.
        "antigravity" => {
            // An added account (`context.accountEnvironment`) brings its own `GEMINI_HOME` and never the saved key.
            let account = context.account_environment();
            let account_home = account.iter().find(|(name, _)| name == "GEMINI_HOME").map(|(_, value)| value.clone());
            let home = std::env::home_dir().unwrap_or_default();
            let gemini_home =
                antigravity::gemini_home(account_home.or_else(|| std::env::var("GEMINI_HOME").ok()).as_deref(), &home);
            let app_data = gemini_home.join(antigravity::APP_DATA_DIR);
            let variables = context.provider_environment("antigravity");
            let key = if account.is_empty() { antigravity::saved_key(context.api_key("antigravity"), &variables) } else { None };
            // `extraEnv`: the old token is imported, then the agent environment, the saved key, the user's variables.
            antigravity::import_token(&app_data);
            let mut env = cli::cli_path_environment(cli);
            env.extend(antigravity::PROCESS_ENV.iter().map(|(name, value)| (name.to_string(), value.to_string())));
            if !profile {
                env.extend(context.agent_environment());
            }
            let account_state = account.clone();
            env.extend(account);
            if let Some(key) = &key {
                codebot_runtime::redaction::register_secret_value(key, false);
                env.push(("GEMINI_API_KEY".into(), key.clone()));
            }
            env.extend(variables.iter().cloned());
            let token_file = app_data.join(antigravity::TOKEN_FILE);
            let email = if key.is_some() { None } else { antigravity::read_email(&token_file) };
            let unreadable = if account_state.is_empty() {
                "error.provider.geminiSettingsUnreadable"
            } else {
                "error.provider.geminiAccountSettingsUnreadable"
            };
            let gemini = GeminiOptions {
                app_data,
                uses_key: key.is_some(),
                account: (key.is_none() && !profile).then(|| AntigravityAccount::new(token_file)),
                settings_unreadable: text(unreadable),
            };
            let discovery = std::env::temp_dir().join("codebot-custom-agents").join("antigravity");
            let _ = std::fs::create_dir_all(&discovery);
            Some(FacadeSpec {
                provider: "antigravity".into(),
                label: super::drivers::provider_name("antigravity").into(),
                flavor: "antigravity".into(),
                executable: cli.executable.clone(),
                args: antigravity::argv(&gemini_home),
                env,
                discovery_cwd: discovery.to_string_lossy().into_owned(),
                request_timeout,
                turn_stall: None,
                allow_no_models: false,
                no_models_when_signed_out: false,
                sign_in_message: text("error.provider.antigravitySignIn"),
                kimi: None,
                authenticate: None,
                profile_generation: false,
                antigravity: Some(AntigravityOptions { email, gemini }),
                tool_gate: context.tool_gate(),
                confine: confinement.map(|confinement| {
                    Confine::new(confinement, move || {
                        let state = super::confinement::antigravity_state_paths(&Env(&account_state));
                        if !account_state.is_empty() {
                            for folder in &state.writable {
                                super::confinement::make_private_folder(std::path::Path::new(folder));
                            }
                        }
                        state
                    })
                }),
                own_mcp_server_names: Some(antigravity::own_mcp_server_names),
                extras: SpecExtras {
                    pays_per_use: key.is_some() || antigravity::has_own_key(&variables),
                    key_refused_message: key.map(|_| text("error.provider.geminiKeyRefused")),
                    ..SpecExtras::default()
                },
            })
        }
        // The `cursor` driver: `acpClient(cli, timeout, { provider: "cursor", flavor: CURSOR_ACP_FLAVOR, argv: ["acp"],
        // env: {}, extraEnv: agentEnvironment, signInMessage, readRateLimits, ... })`.
        "cursor" => {
            let mut env = cli::cli_path_environment(cli);
            if !profile {
                env.extend(context.agent_environment());
            }
            if confinement.is_some() {
                env.extend(super::confinement::cursor_confined_env());
            }
            // A key account (`keyEnvironment(key)`): the account's key in place of the own sign-in.
            let account = context.account_environment();
            let own_sign_in = account.is_empty();
            env.extend(account);
            Some(FacadeSpec {
                provider: "cursor".into(),
                label: super::drivers::provider_name("cursor").into(),
                flavor: "cursor".into(),
                executable: cli.executable.clone(),
                args: vec!["acp".into()],
                env,
                discovery_cwd: std::env::current_dir().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default(),
                request_timeout,
                turn_stall: None,
                allow_no_models: false,
                no_models_when_signed_out: false,
                sign_in_message: text("error.provider.cursorSignIn"),
                authenticate: None,
                kimi: None,
                profile_generation: false,
                antigravity: None,
                tool_gate: context.tool_gate(),
                confine: confinement
                    .map(|confinement| Confine::new(confinement, || super::confinement::cursor_state_paths(&Env(&[])))),
                own_mcp_server_names: None,
                extras: SpecExtras {
                    cursor: (own_sign_in && !profile).then(CursorAccount::default),
                    key_refused_message: (!own_sign_in && !profile)
                        .then(|| text_with("error.provider.accountKeyRefused", &[("provider", Param::Text("Cursor"))])),
                    ..SpecExtras::default()
                },
            })
        }
        other => super::acp_drivers::spec(other, cli, request_timeout, context, profile, confinement),
    }
}

const GROK_API_KEY_METHOD: &str = "xai.api_key";

/// `authenticate` of `grok-client.ts`: the API key when `XAI_API_KEY` is set, else the cached login token.
fn grok_auth_method(agent_environment: &[(String, String)]) -> String {
    let key = agent_environment
        .iter()
        .rev()
        .find(|(name, _)| name == "XAI_API_KEY")
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var("XAI_API_KEY").ok());
    if key.is_some_and(|value| !value.trim().is_empty()) {
        GROK_API_KEY_METHOD
    } else {
        "cached_token"
    }
    .into()
}

/// `GROK_FEATURE_SWITCHES`: the key in Grok's configuration and the variable.
const GROK_FEATURE_SWITCHES: [(&[&str], &str); 4] = [
    (&["features", "feedback"], "GROK_FEEDBACK_ENABLED"),
    (&["workflows", "enabled"], "GROK_WORKFLOWS"),
    (&["features", "turn_summary"], "GROK_TURN_SUMMARY"),
    (&["compat", "claude", "skills"], "GROK_CLAUDE_SKILLS_ENABLED"),
];

/// `grokConfigLayers(env, grokHome)`: `None` when one of them cannot be read.
fn grok_config_layers(home: &Path, config_path: Option<String>, inline: Option<String>) -> Option<Vec<Value>> {
    let files = [Some(home.join("managed_config.toml")), Some(home.join("config.toml")), config_path.map(PathBuf::from)];
    let mut layers = Vec::new();
    for file in files.into_iter().flatten() {
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        let json = file.extension().is_some_and(|extension| extension == "json");
        layers.push(if json { serde_json::from_str(&text).ok()? } else { toml::from_str::<Value>(&text).ok()? });
    }
    if let Some(inline) = inline {
        layers.push(serde_json::from_str(&inline).ok()?);
    }
    layers.iter().all(Value::is_object).then_some(layers)
}

/// `grokFeatureEnvironment(env, home)`: the features that the user did not set are off.
fn grok_feature_environment(get: impl Fn(&str) -> Option<String>, home: &Path) -> Vec<(String, String)> {
    let Some(layers) = grok_config_layers(home, get("GROK_CONFIG_PATH"), get("GROK_CONFIG")) else { return Vec::new() };
    let is_set = |key: &[&str]| {
        layers.iter().any(|layer| key.iter().try_fold(layer, |value, part| value.as_object()?.get(*part)).is_some())
    };
    let off = GROK_FEATURE_SWITCHES.iter().filter(|(key, name)| get(name).is_none() && !is_set(key));
    off.map(|(_, name)| (name.to_string(), "0".to_string())).collect()
}

/// `grokMcpStartupEnvironment` and `grokFeatureEnvironment` of `grok-client.ts`.
fn grok_extra_env(agent_environment: &[(String, String)]) -> Vec<(String, String)> {
    let get = |name: &str| {
        agent_environment
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var(name).ok())
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let mut out = Vec::new();
    if get("MCP_TIMEOUT").is_none() && get("GROK_MCP_STARTUP_TIMEOUT_SECS").is_none() {
        out.push((
            "GROK_MCP_STARTUP_TIMEOUT_SECS".to_string(),
            "60".to_string(),
        ));
    }
    let home = get("GROK_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".grok")))
        .unwrap_or_default();
    out.extend(grok_feature_environment(get, &home));
    out
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn id_text(id: &Value) -> String {
    match id {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `hostFailure(error, method, label)`: a timeout, a busy session, a turn the agent started and an ended agent keep
/// their kind, and so do the two answers that the runtime knows by their code (a refused sign-in, an internal failure
/// of OpenCode); anything else is a plain error with the facade's text.
fn facade_failure(error: ClientError, method: &str, label: &str) -> ClientFailure {
    match error {
        ClientError::Rpc(RpcError::Timeout { .. }) => {
            ClientFailure::Timeout { provider_name: label.to_string(), method: method.to_string() }
        }
        ClientError::Rpc(RpcError::TimedOut(message)) => ClientFailure::TimedOut(message),
        ClientError::SessionBusy | ClientError::AcpSessionBusy(_) => {
            ClientFailure::SessionBusy(text_with("error.provider.acpSessionBusy", &[("provider", Param::Text(label))]))
        }
        ClientError::SettingsConflict(message) => ClientFailure::SettingsConflict(message),
        ClientError::ModelNotOffered(message) => ClientFailure::ModelNotOffered(message),
        ClientError::TurnActive(_) => ClientFailure::TurnActive(format!("{label} is in a turn that it started itself.")),
        ClientError::SignIn(message) => ClientFailure::SignIn(message),
        ClientError::Rpc(RpcError::ProcessExit { message, detail }) => ClientFailure::ProcessExit { message, detail },
        ClientError::Rpc(RpcError::Remote { code, message, data })
            if code == AUTH_REQUIRED || message == OPENCODE_INTERNAL_FAILURE =>
        {
            ClientFailure::Rpc { code, message, data }
        }
        other => ClientFailure::Other(other.to_string()),
    }
}

/// `#withPreparedImages`: the large pictures of a message, fitted for the model.
fn with_fitted_pictures(mut params: Value) -> Value {
    for item in params.get_mut("input").and_then(Value::as_array_mut).into_iter().flatten() {
        let is_picture = item.get("type").and_then(Value::as_str) == Some("localImage");
        let Some(path) = item.get("path").and_then(Value::as_str).filter(|_| is_picture).map(str::to_string) else { continue };
        if !std::fs::metadata(&path).is_ok_and(|file| file.len() > PICTURE_FIT_BYTES) {
            continue;
        }
        if let Some((mime, data)) = std::fs::read(&path).ok().and_then(|file| crate::tools::fitted_picture(&file)) {
            *item = json!({ "type": "preparedImage", "path": path, "mimeType": mime, "data": data });
        }
    }
    params
}

/// The turn bookkeeping of the TS adapter (`#activeTurns`, `#finishedTurns`).
#[derive(Default)]
struct Turns {
    active: HashMap<String, String>,
    finished: VecDeque<String>,
    /// `#openingTurns`: the threads whose `turn/start` is on its way.
    opening: HashMap<String, usize>,
}

/// Counts the thread of a `turn/start` as opening until the request ends.
struct Opening {
    turns: Arc<Mutex<Turns>>,
    thread: String,
}

impl Opening {
    fn new(turns: &Arc<Mutex<Turns>>, thread: &str) -> Self {
        *lock(turns).opening.entry(thread.to_string()).or_default() += 1;
        Self { turns: Arc::clone(turns), thread: thread.to_string() }
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        let mut turns = lock(&self.turns);
        if let Some(count) = turns.opening.get_mut(&self.thread) {
            *count -= 1;
            if *count == 0 {
                turns.opening.remove(&self.thread);
            }
        }
    }
}

impl Turns {
    const FINISHED_LIMIT: usize = 64;

    /// `#noteStartedTurn`: the `turn/start` answer can come before `turn/started`; a turn that already completed is not
    /// set again.
    fn note_started(&mut self, thread_id: &str, turn_id: &str) {
        let key = format!("{thread_id}:{turn_id}");
        if let Some(at) = self.finished.iter().position(|finished| *finished == key) {
            self.finished.remove(at);
            return;
        }
        self.active.entry(thread_id.to_string()).or_insert_with(|| turn_id.to_string());
    }

    /// The `turn/started` and `turn/completed` notifications.
    fn note(&mut self, method: &str, params: &Value) {
        let thread = params.get("threadId").and_then(Value::as_str);
        let turn = params.get("turn").and_then(|turn| turn.get("id")).map(id_text);
        let (Some(thread), Some(turn)) = (thread, turn) else { return };
        match method {
            "turn/started" => {
                self.active.insert(thread.to_string(), turn);
            }
            "turn/completed" => {
                self.finished.push_back(format!("{thread}:{turn}"));
                if self.finished.len() > Self::FINISHED_LIMIT {
                    self.finished.pop_front();
                }
                self.active.remove(thread);
            }
            _ => {}
        }
    }
}

/// A provider client whose ACP facade runs in this process.
pub struct AcpFacadeRuntimeClient {
    spec: FacadeSpec,
    flavor: Flavor,
    facade: Arc<Mutex<Option<AcpFacade>>>,
    sender: Mutex<Option<mpsc::UnboundedSender<RuntimeEvent>>>,
    /// The stream's sender for the bridge's tool requests (set by `start`).
    requests_out: Arc<Mutex<Option<mpsc::UnboundedSender<RuntimeEvent>>>>,
    events: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    running: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    image_input: AtomicBool,
    reopens: AtomicBool,
    open_threads: Mutex<HashSet<String>>,
    turns: Arc<Mutex<Turns>>,
    /// `#bridge`, `#bridgeSessions` (by thread id) and `#computerUse`.
    bridge: McpBridge,
    bridge_sessions: Arc<Mutex<HashMap<String, BridgeSession>>>,
    computer_use: Mutex<HashMap<String, bool>>,
    /// `#toolRequests` and `#bridgeRequests`: the tool calls that wait for the app's answer.
    tool_requests: Arc<Mutex<ToolRequests>>,
    /// `options.mcpServers` with `reportMcpDrops`: the user's MCP servers of each session.
    mcp: Option<Arc<dyn McpServerSource>>,
    reports: Arc<McpReports>,
    /// `options.history`: the app's store of the finished turns.
    history: Option<Arc<dyn ProviderHistory>>,
    /// The stdio relays of the user's MCP servers of each thread (`#relayStdioMcpServers`).
    relays: Mutex<HashMap<String, Vec<Arc<StdioMcpRelay>>>>,
    /// The threads that keep no history (`persistSession: false`).
    no_history: Arc<Mutex<HashSet<String>>>,
    /// The model of each thread (OpenCode's `servesModel` check).
    thread_models: Mutex<HashMap<String, String>>,
}

/// The tool calls of the agent that wait for the app's answer, and the options of each request.
#[derive(Default)]
struct ToolRequests {
    waiting: HashMap<String, oneshot::Sender<Result<Value, String>>>,
    options: HashMap<String, RequestOptions>,
}

impl ToolRequests {
    fn forget(&mut self, id: &str) {
        self.waiting.remove(id);
        self.options.remove(id);
    }
}

/// What `#prepare` made for a `thread/start`, `thread/resume` or `codebot/historyFragments`.
struct Prepared {
    params: Value,
    history: bool,
    requested: Option<String>,
    computer_use: bool,
    created: Option<BridgeSession>,
    /// The thread id that the session's active-turn reader looks up (`threadId` of `#prepare`).
    thread: Arc<Mutex<Option<String>>>,
    /// The stdio relays started for the user's MCP servers of this session.
    relays: Vec<Arc<StdioMcpRelay>>,
    /// `persistSession: false`.
    no_history: bool,
}

/// `isDynamicToolNamespace`.
fn is_dynamic_namespace(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("namespace")
        && value.get("name").is_some_and(Value::is_string)
        && value.get("tools").and_then(Value::as_array).is_some_and(|tools| {
            tools.iter().all(|tool| {
                tool.get("type").and_then(Value::as_str) == Some("function")
                    && tool.get("name").is_some_and(Value::is_string)
                    && tool.get("inputSchema").is_some_and(Value::is_object)
            })
        })
}

/// A tool call through the bridge as an `item/tool/call` server request (`PendingServerRequests.call`): the app's
/// answer, or the cancellation when the bridge's signal aborts first.
async fn call_app(
    requests: &Mutex<ToolRequests>,
    out: &Mutex<Option<mpsc::UnboundedSender<RuntimeEvent>>>,
    params: Value,
    signal: &CallSignal,
    options: RequestOptions,
) -> Result<Value, String> {
    if signal.is_aborted() {
        return Err(PROVIDER_CANCELLED.into());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let (answer, answered) = oneshot::channel();
    {
        let mut requests = lock(requests);
        requests.waiting.insert(id.clone(), answer);
        requests.options.insert(id.clone(), options);
    }
    let request = RuntimeEvent::Request { id: json!(id), method: "item/tool/call".into(), params };
    if !lock(out).as_ref().is_some_and(|out| out.send(request).is_ok()) {
        lock(requests).forget(&id);
        return Err(SESSION_STOPPED.into());
    }
    tokio::select! {
        answer = answered => answer.unwrap_or_else(|_| Err(SESSION_STOPPED.into())),
        () = signal.aborted() => {
            lock(requests).forget(&id);
            // The request's own signal aborts with it: the app stops waiting too.
            if let Some(out) = lock(out).as_ref() {
                let _ = out.send(RuntimeEvent::RequestCancelled {
                    id: json!(id),
                    provider_stopped_waiting: signal.provider_stopped_waiting(),
                });
            }
            Err(PROVIDER_CANCELLED.into())
        }
    }
}

impl AcpFacadeRuntimeClient {
    pub fn new(spec: FacadeSpec) -> Self {
        let (sender, events) = mpsc::unbounded_channel();
        Self {
            flavor: flavor_from_key(&spec.flavor),
            reports: McpReports::new(&spec.provider, &spec.label, None),
            spec,
            facade: Arc::default(),
            sender: Mutex::new(Some(sender)),
            requests_out: Arc::default(),
            events: Mutex::new(Some(events)),
            running: Arc::default(),
            stopping: Arc::default(),
            image_input: AtomicBool::new(false),
            reopens: AtomicBool::new(false),
            open_threads: Mutex::default(),
            turns: Arc::default(),
            bridge: McpBridge::new(),
            bridge_sessions: Arc::default(),
            computer_use: Mutex::default(),
            tool_requests: Arc::default(),
            mcp: None,
            history: None,
            relays: Mutex::default(),
            no_history: Arc::default(),
            thread_models: Mutex::default(),
        }
    }

    /// The user's MCP servers and the history store of the app (`options.mcpServers`, `options.history`).
    pub fn with_sources(mut self, mcp: Option<Arc<dyn McpServerSource>>, history: Option<Arc<dyn ProviderHistory>>) -> Self {
        self.reports = McpReports::new(&self.spec.provider, &self.spec.label, mcp.clone());
        self.mcp = mcp;
        self.history = history;
        self
    }

    /// `acpMcpServers(usableMcpServers(...))` of a session: the user's MCP servers that the agent may use, in ACP
    /// form, with the stdio servers relayed over HTTP when the flavor needs it (`#relayStdioMcpServers`).
    async fn user_mcp_servers(&self, params: &Value, cwd: &str, bridge_count: usize) -> Result<(Vec<Value>, Vec<Arc<StdioMcpRelay>>), ClientFailure> {
        let Some(source) = &self.mcp else { return Ok((Vec::new(), Vec::new())) };
        if self.spec.profile_generation {
            return Ok((Vec::new(), Vec::new()));
        }
        let agent_id = params.get("codebotAgentId").and_then(Value::as_str).map(str::to_string);
        let computer_use = params.get("computerUse") != Some(&Value::Bool(false));
        let usable = source.usable(agent_id, computer_use).await.map_err(ClientFailure::Other)?;
        // `REMOTE_SHARED_FLAVOR` relays no stdio servers: the server does not run them.
        let relays_stdio = match flavor_flag(self.flavor, "relayStdioMcpServers") {
            _ if self.spec.extras.opencode_remote.is_some() => false,
            Value::Bool(true) => true,
            Value::String(when) => when == "unconfined" && self.spec.confine.is_none(),
            _ => false,
        };
        let own = self.own_mcp_server_names(cwd);
        let limit = flavor_value(self.flavor, "mcpServerLimit").as_u64().map(|limit| (limit as usize).saturating_sub(bridge_count));
        let form = McpForm { grok_names: self.flavor == Flavor::Grok, relays_stdio, limit };
        let handoff = acp_mcp_servers(&usable, &own, &form);
        source.report_drops(&self.spec.provider, &Value::Array(handoff.dropped));
        self.reports.handed_over(handoff.names);
        if !relays_stdio {
            return Ok((handoff.servers, Vec::new()));
        }
        let mut servers = Vec::new();
        let mut relays = Vec::new();
        let base: Vec<(String, String)> = codebot_bridge::process::environment().chain(self.spec.env.iter().cloned()).collect();
        for server in handoff.servers {
            if server.get("type").is_some() {
                servers.push(server);
                continue;
            }
            let text = |key: &str| server.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
            let mut env = base.clone();
            for pair in server.get("env").and_then(Value::as_array).into_iter().flatten() {
                let (Some(name), Some(value)) = (pair.get("name").and_then(Value::as_str), pair.get("value").and_then(Value::as_str)) else {
                    continue;
                };
                env.retain(|(known, _)| known != name);
                env.push((name.to_string(), value.to_string()));
            }
            let working = text("cwd");
            let (reports, name) = (Arc::clone(&self.reports), text("name"));
            let launch = StdioMcpLaunch {
                command: text("command"),
                args: server.get("args").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect(),
                windows_verbatim: false,
                env,
                cwd: if working.is_empty() { cwd.to_string() } else { std::path::Path::new(cwd).join(working).to_string_lossy().into_owned() },
                on_start_abandoned: Some(Arc::new(move || reports.start_abandoned(&name))),
            };
            match StdioMcpRelay::start(launch, RelayTimings::default()).await {
                Ok(relay) => {
                    servers.push(json!({
                        "type": "http",
                        "name": server["name"],
                        "url": relay.url,
                        "headers": [{ "name": "Authorization", "value": format!("Bearer {}", relay.token) }],
                    }));
                    relays.push(Arc::new(relay));
                }
                Err(error) => {
                    close_relays(relays).await;
                    return Err(ClientFailure::Other(codebot_runtime::redaction::redact_text(&error)));
                }
            }
        }
        Ok((servers, relays))
    }

    /// `#callTool`: a tool call of the agent through the bridge; the app answers it like any `item/tool/call`. A call
    /// of the thread's own turn reports its start and end to the facade (`codebot/toolCall`), and a wait for the user
    /// gets an answer before the agent gives the call up (`answerBeforeMs`).
    fn tool_caller(&self) -> ToolCaller {
        let limit = flavor_value(self.flavor, "mcpToolCallLimitMs").as_u64().map(|limit| limit.saturating_sub(ANSWER_MARGIN_MS));
        let (requests, out) = (Arc::clone(&self.tool_requests), Arc::clone(&self.requests_out));
        let (turns, facade) = (Arc::clone(&self.turns), Arc::clone(&self.facade));
        Arc::new(move |call: BridgeCall, signal: CallSignal, detach_after_ms: Option<u64>, subagent: bool| {
            let (requests, out) = (Arc::clone(&requests), Arc::clone(&out));
            let own = lock(&turns).active.get(&call.thread_id) == Some(&call.turn_id);
            let facade = if own { lock(&facade).clone() } else { None };
            Box::pin(async move {
                let report = |phase: &str| {
                    let Some(facade) = facade.clone() else { return };
                    let params = json!({ "threadId": call.thread_id, "turnId": call.turn_id, "phase": phase });
                    tokio::spawn(async move {
                        let _ = facade.request("codebot/toolCall", &params).await;
                    });
                };
                report("start");
                let answer_before_ms = if own { [limit, detach_after_ms].into_iter().flatten().min() } else { None };
                let options = RequestOptions { detach_after_ms, answer_before_ms, subagent };
                let result = call_app(&requests, &out, call.to_value(), &signal, options).await;
                report("end");
                result
            })
        })
    }

    /// `#prepare` of `thread/start`, `thread/resume` and `codebot/historyFragments`: the bridge session of the thread
    /// (kept, or made for its dynamic tools), its servers as `codebotBridgeServers`, and the redacted instructions
    /// file.
    async fn prepare(&self, method: &str, params: Value) -> Result<Prepared, ClientFailure> {
        let history = method == "codebot/historyFragments";
        let listed: Vec<Value> = params
            .get("dynamicTools")
            .and_then(Value::as_array)
            .map(|tools| tools.iter().filter(|tool| is_dynamic_namespace(tool)).cloned().collect())
            .unwrap_or_default();
        let given = if params.get("channelTools") == Some(&Value::Bool(true)) {
            with_channel_tools(&listed, &self.spec.tool_gate)
        } else {
            listed
        };
        let tools = if flavor_flag(self.flavor, "catalogAsMcpTools") == Value::Bool(true) {
            with_catalog_tools(&given, &self.spec.provider, &self.spec.tool_gate)
        } else {
            given
        };
        let requested = params.get("threadId").and_then(Value::as_str).map(str::to_string);
        // `computerUseParam`: on unless the params turn it off.
        let computer_use = params.get("computerUse") != Some(&Value::Bool(false));
        if let Some(id) = &requested
            && lock(&self.bridge_sessions).contains_key(id)
            && lock(&self.computer_use).get(id) != Some(&computer_use)
            && !lock(&self.turns).active.contains_key(id)
        {
            // The host closes an idle thread whose computer use changed; its bridge session goes with it.
            self.close_thread_bridge(id);
        }
        let kept = requested.as_ref().and_then(|id| lock(&self.bridge_sessions).get(id).map(BridgeSession::servers));
        let thread = Arc::new(Mutex::new(requested.clone()));
        let mut created = None;
        if !tools.is_empty() && kept.is_none() {
            let namespaces = tools.iter().filter_map(ToolNamespace::from_value).collect();
            let (turns, reader) = (Arc::clone(&self.turns), Arc::clone(&thread));
            let active: ActiveTurn = Arc::new(move || {
                let thread = lock(&reader).clone()?;
                lock(&turns).active.get(&thread).cloned()
            });
            let per_directory = flavor_flag(self.flavor, "mcpServersPerDirectory") == Value::Bool(true)
                && self.spec.extras.opencode_remote.is_none();
            let directory = params.get("cwd").and_then(Value::as_str).filter(|_| per_directory);
            let session = self
                .bridge
                .create_session(
                    &requested.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                    namespaces,
                    active,
                    self.tool_caller(),
                    directory,
                )
                .await
                .map_err(ClientFailure::Other)?;
            created = Some(session);
        }
        let servers = kept.or_else(|| created.as_ref().map(BridgeSession::servers)).unwrap_or_default();
        let (user_servers, relays) = if history {
            (Vec::new(), Vec::new())
        } else {
            let cwd = params.get("cwd").and_then(Value::as_str).unwrap_or_default().to_string();
            match self.user_mcp_servers(&params, &cwd, servers.len()).await {
                Ok(found) => found,
                Err(failure) => {
                    if let Some(session) = created {
                        session.close();
                    }
                    return Err(failure);
                }
            }
        };
        if !history {
            self.enable_own_servers(&params, &servers);
        }
        let no_history = params.get("persistSession") == Some(&Value::Bool(false));
        let mut record = match params {
            Value::Object(record) => record,
            _ => serde_json::Map::new(),
        };
        if self.mcp.is_some() && !history {
            record.insert("codebotMcpServers".into(), Value::Array(user_servers));
        }
        // The app's `redactText` runs here; the facade only escapes the tags.
        if let Some(file) = record.get_mut("instructionsFile").and_then(Value::as_object_mut)
            && let Some(text) = file.get("text").and_then(Value::as_str)
        {
            let redacted = codebot_runtime::redaction::redact_text(text);
            file.insert("text".into(), Value::String(redacted));
        }
        record.insert("dynamicTools".into(), Value::Array(tools));
        record.insert("codebotBridgeServers".into(), Value::Array(servers));
        Ok(Prepared { params: Value::Object(record), history, requested, computer_use, created, thread, relays, no_history })
    }

    /// `enableMcpServers` (Cursor): CodeBot's own servers must not be off in the agent's own list.
    fn enable_own_servers(&self, params: &Value, servers: &[Value]) {
        if self.flavor != Flavor::Cursor {
            return;
        }
        let names: Vec<String> = servers.iter().filter_map(|server| server.get("name").and_then(Value::as_str)).map(str::to_string).collect();
        let cwd = params.get("cwd").and_then(Value::as_str).unwrap_or_default();
        if let Err(error) = cursor_servers::enable(&Env(&self.spec.env), cwd, &names)
            && let Some(out) = lock(&self.requests_out).as_ref()
        {
            let message = format!("CodeBot could not turn on its {} MCP servers: {error}", self.spec.label);
            let message = codebot_runtime::redaction::redact_text(&message);
            let _ = out.send(RuntimeEvent::Diagnostic { message, during_stop: false, stderr: false });
        }
    }

    /// `done` and `failed` of `#prepare`: the opened thread keeps the new bridge session; else it closes.
    fn settle(&self, prepared: Prepared, result: Option<&Value>) {
        let Some(result) = result else {
            if let Some(session) = prepared.created {
                session.close();
            }
            spawn_close_relays(prepared.relays);
            return;
        };
        let id = if prepared.history {
            if result.get("opened") == Some(&Value::Bool(true)) { prepared.requested.clone() } else { None }
        } else {
            result.get("thread").and_then(|thread| thread.get("id")).and_then(Value::as_str).map(str::to_string)
        };
        let Some(id) = id else {
            if prepared.history
                && let Some(session) = prepared.created
            {
                session.close();
            }
            spawn_close_relays(prepared.relays);
            return;
        };
        if !prepared.relays.is_empty() || lock(&self.relays).contains_key(&id) {
            let replaced = lock(&self.relays).insert(id.clone(), prepared.relays);
            spawn_close_relays(replaced.unwrap_or_default());
        }
        if prepared.no_history {
            lock(&self.no_history).insert(id.clone());
        }
        *lock(&prepared.thread) = Some(id.clone());
        self.reports.opened(&id);
        lock(&self.open_threads).insert(id.clone());
        lock(&self.computer_use).insert(id.clone(), prepared.computer_use);
        if let Some(session) = prepared.created {
            session.set_thread_id(&id);
            lock(&self.bridge_sessions).insert(id, session);
        }
    }

    /// `mcpServersLoadWithSession` (Cursor): the agent opened the session without a word to CodeBot's own MCP servers.
    fn tools_not_loaded(&self, prepared: &Prepared) -> bool {
        if prepared.history || flavor_flag(self.flavor, "mcpServersLoadWithSession") != Value::Bool(true) {
            return false;
        }
        match &prepared.created {
            Some(session) => !session.reached(),
            None => prepared.requested.as_ref().is_some_and(|id| lock(&self.bridge_sessions).get(id).is_some_and(|session| !session.reached())),
        }
    }

    /// `#closeThreadBridge`.
    fn close_thread_bridge(&self, thread_id: &str) {
        if let Some(session) = lock(&self.bridge_sessions).remove(thread_id) {
            session.close();
        }
        lock(&self.computer_use).remove(thread_id);
        let relays = lock(&self.relays).remove(thread_id);
        spawn_close_relays(relays.unwrap_or_default());
    }

    /// `#closeBridge`: the waiting tool calls fail, every session closes and the bridge stops listening.
    async fn close_bridge(&self) {
        let waiting: Vec<_> = {
            let mut requests = lock(&self.tool_requests);
            requests.options.clear();
            requests.waiting.drain().map(|(_, answer)| answer).collect()
        };
        for answer in waiting {
            let _ = answer.send(Err(SESSION_STOPPED.into()));
        }
        let sessions: Vec<BridgeSession> = lock(&self.bridge_sessions).drain().map(|(_, session)| session).collect();
        for session in sessions {
            session.close();
        }
        lock(&self.computer_use).clear();
        let relays: Vec<Arc<StdioMcpRelay>> = lock(&self.relays).drain().flat_map(|(_, relays)| relays).collect();
        close_relays(relays).await;
        self.bridge.close().await;
    }

    /// `mcp.listedWithin` of the thread's bridge session.
    fn tool_lists(&self) -> ToolLists {
        let sessions = Arc::clone(&self.bridge_sessions);
        ToolLists(Arc::new(move |thread, from, limit| lock(&sessions).get(thread).is_none_or(|session| session.listed_within(from, limit))))
    }

    fn facade(&self) -> Option<AcpFacade> {
        lock(&self.facade).clone()
    }

    fn options(&self) -> FacadeOptions {
        let spec = &self.spec;
        FacadeOptions {
            discovery_cwd: spec.discovery_cwd.clone(),
            turn_stall: spec.turn_stall,
            mcp_servers: Vec::new(),
            steer_extension: true,
            discovery_timeout: spec.request_timeout,
            provider: spec.provider.clone(),
            allow_no_models: spec.allow_no_models,
            no_models_when_signed_out: spec.no_models_when_signed_out,
            sign_in_message: spec.sign_in_message.clone(),
            account: spec.antigravity.as_ref().map(|options| json!({ "email": options.email })),
            authenticate: spec.authenticate.clone().or_else(|| {
                spec.antigravity.as_ref().filter(|options| options.gemini.uses_key).map(|_| antigravity::GEMINI_API_KEY_METHOD.to_string())
            }),
            pays_per_use: spec.extras.pays_per_use,
            session_meta: spec.antigravity.as_ref().map(|_| json!({"antigravity": {"disabledTools": ["schedule", "run_workflow"]}})),
            record_history: self.history.is_some(),
            request_timeout: spec.request_timeout,
            grok: self.flavor == Flavor::Grok,
            gemini: spec.antigravity.as_ref().map(|options| options.gemini.clone()),
            cursor: spec.extras.cursor.clone(),
            key_refused_message: spec.extras.key_refused_message.clone(),
            kimi: spec.kimi.as_ref().map(|readers| {
                codebot_providers::kimi::KimiAccount::new(
                    readers.python,
                    readers.sign_in_check,
                    readers.agent_environment.iter().cloned().collect(),
                )
            }),
            profile_generation: spec.profile_generation,
            media_generation: spec.extras.media_generation,
            confined: spec.confine.is_some(),
            label: spec.label.clone(),
            additional_models: spec.extras.additional_models.clone(),
            encodes_model_ids: spec.extras.encodes_model_ids,
            signed_out_when_only_method: spec.extras.signed_out_when_only_method.clone(),
            known_models: spec.extras.known_models.clone(),
            one_chat: spec.extras.one_chat,
            tool_lists: Some(self.tool_lists()),
            opencode: spec.extras.opencode.as_ref().map(|opencode| {
                codebot_providers::opencode_usage::OpenCodeAccount::new(
                    (opencode.agent_environment)().into_iter().collect(),
                    (opencode.api_key)(),
                )
            }),
            opencode_remote: spec.extras.opencode_remote.is_some(),
            // `REMOTE_SHARED_FLAVOR` has no child session updates.
            flavor_overrides: if spec.extras.opencode_remote.is_some() {
                vec![("childSessionUpdates".to_string(), Value::Null)]
            } else {
                Vec::new()
            },
            ..FacadeOptions::default()
        }
    }

    /// `#withAgentEnvironment`: the Kimi readers read the agent environment of now; the OpenCode readers read the
    /// agent environment and the Go key again at each request (`codebotAgentEnvironment`, `codebotOpenCodeKey`).
    fn with_agent_environment(&self, params: Value) -> Value {
        if let Some(opencode) = &self.spec.extras.opencode {
            let environment: serde_json::Map<String, Value> =
                (opencode.agent_environment)().into_iter().map(|(name, value)| (name, json!(value))).collect();
            let key = (opencode.api_key)();
            return match params {
                Value::Object(mut record) => {
                    record.insert("codebotAgentEnvironment".into(), Value::Object(environment));
                    record.insert("codebotOpenCodeKey".into(), json!(key));
                    Value::Object(record)
                }
                Value::Null => json!({ "codebotAgentEnvironment": environment, "codebotOpenCodeKey": key }),
                other => other,
            };
        }
        let Some(KimiReaders { agent_environment: environment, .. }) = &self.spec.kimi else { return params };
        let environment: serde_json::Map<String, Value> =
            environment.iter().map(|(name, value)| (name.clone(), json!(value))).collect();
        match params {
            Value::Object(mut record) => {
                record.insert("codebotAgentEnvironment".into(), Value::Object(environment));
                Value::Object(record)
            }
            Value::Null => json!({ "codebotAgentEnvironment": environment }),
            other => other,
        }
    }

    /// OpenCode: the model of each thread, the refusal of a model of a held-back custom endpoint (`servesModel`,
    /// `#requireServedModel`) and the custom endpoint of the turn's model (`customEndpoint`, `codebotOpenCode`).
    fn with_opencode_turn(&self, method: &str, params: Value) -> Result<Value, ClientFailure> {
        let Some(opencode) = &self.spec.extras.opencode else { return Ok(params) };
        let thread = params.get("threadId").and_then(Value::as_str).map(str::to_string);
        let given = params.get("model").and_then(Value::as_str).filter(|model| !model.is_empty()).map(str::to_string);
        if matches!(method, "thread/start" | "thread/resume" | "turn/start")
            && let (Some(thread), Some(model)) = (&thread, &given)
        {
            lock(&self.thread_models).insert(thread.clone(), model.clone());
        }
        if method != "turn/start" {
            return Ok(params);
        }
        let model = given.or_else(|| thread.and_then(|thread| lock(&self.thread_models).get(&thread).cloned()));
        if let Some(model) = &model
            && opencode.serves_model.as_ref().is_some_and(|serves| !serves(model))
        {
            return Err(ClientFailure::Other(text("error.agent.endpointRemoved")));
        }
        // The custom endpoint models go along even without a chosen model: the turn may run OpenCode's default
        // model or switch models, and the 30-minute limit follows the session's current model.
        let endpoint_models = codebot_providers::opencode_config::custom_endpoint_model_ids(&opencode.endpoints);
        let endpoint = model.as_deref().and_then(|model| codebot_providers::opencode_config::custom_endpoint_of_model(model, &opencode.endpoints));
        if endpoint.is_none() && endpoint_models.is_empty() {
            return Ok(params);
        }
        let mut facts = json!({ "endpointModels": endpoint_models });
        if let Some((name, credentials)) = endpoint {
            facts["model"] = json!(model);
            facts["endpoint"] = json!({ "name": name, "hasCredentials": credentials });
        }
        let mut params = params;
        if let Value::Object(record) = &mut params {
            record.insert("codebotOpenCode".into(), facts);
        }
        Ok(params)
    }

    /// `modelName: openCodeModelName(id, name, endpoints)` (no endpoints on an OpenCode server).
    fn with_opencode_names(&self, mut result: Value) -> Value {
        let endpoints = match (&self.spec.extras.opencode, &self.spec.extras.opencode_remote) {
            (Some(opencode), _) => opencode.endpoints.as_slice(),
            (None, Some(_)) => &[],
            (None, None) => return result,
        };
        for entry in result.get_mut("data").and_then(Value::as_array_mut).into_iter().flatten() {
            let id = entry.get("model").and_then(Value::as_str).unwrap_or_default().to_string();
            let name = entry.get("displayName").and_then(Value::as_str).unwrap_or_default().to_string();
            entry["displayName"] = json!(codebot_providers::opencode_config::opencode_model_name(&id, &name, endpoints));
        }
        result
    }

    /// `#readCapabilities`: image input and reopening are known after `initialize`.
    async fn read_capabilities(&self, facade: &AcpFacade) {
        if let Ok(capabilities) = facade.request("codebot/capabilities", &json!({})).await {
            self.image_input.store(capabilities.get("imageInput") == Some(&Value::Bool(true)), Ordering::SeqCst);
            self.reopens.store(capabilities.get("reopensSessions") == Some(&Value::Bool(true)), Ordering::SeqCst);
        }
    }

    /// The thread ids of the open threads (`#openThreads`).
    pub fn open_threads(&self) -> Vec<String> {
        let mut threads: Vec<String> = lock(&self.open_threads).iter().cloned().collect();
        threads.sort();
        threads
    }

    /// A turn runs or starts.
    fn works(&self) -> bool {
        let turns = lock(&self.turns);
        !turns.active.is_empty() || !turns.opening.is_empty()
    }

    fn connected(&self) -> bool {
        self.running() && self.facade().is_some_and(|facade| facade.is_running())
    }

    fn signed_in(&self) -> bool {
        self.facade().is_some_and(|facade| facade.is_signed_in())
    }

    fn sign_in_lost(&self) -> bool {
        self.facade().is_some_and(|facade| facade.sign_in_lost())
    }

    fn known_models(&self) -> Vec<codebot_providers::acp_config::AcpModel> {
        self.facade().map(|facade| facade.models()).unwrap_or_default()
    }

    fn agent_version(&self) -> Option<String> {
        self.facade().and_then(|facade| facade.agent_version())
    }

    /// `flavor.ownMcpServerNames(cwd, argv)`: the MCP servers that the agent loads from its own settings.
    fn own_mcp_server_names(&self, cwd: &str) -> Vec<String> {
        self.spec.own_mcp_server_names.map(|names| names(cwd, &self.spec.args)).unwrap_or_default()
    }
}

/// Closes the stdio relays of a session.
async fn close_relays(relays: Vec<Arc<StdioMcpRelay>>) {
    for relay in relays {
        relay.close().await;
    }
}

fn spawn_close_relays(relays: Vec<Arc<StdioMcpRelay>>) {
    if !relays.is_empty() {
        tokio::spawn(close_relays(relays));
    }
}

/// Where the finished turns go (`options.history.append`, `thread.keepsHistory`).
struct HistorySink {
    history: Option<Arc<dyn ProviderHistory>>,
    no_history: Arc<Mutex<HashSet<String>>>,
}

/// The facade's events in the app's form: `exit` of an agent that the facade ended itself is a plain error
/// (`byClient`), any other an `AgentProcessExitError`.
fn forward(
    mut events: mpsc::UnboundedReceiver<FacadeEvent>,
    out: mpsc::UnboundedSender<RuntimeEvent>,
    turns: Arc<Mutex<Turns>>,
    running: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    sink: HistorySink,
    reports: Arc<McpReports>,
) {
    tokio::spawn(async move {
        // The threads whose last turn could not be saved: their `turn/completed` reports a failed turn.
        let mut unsaved: HashSet<String> = HashSet::new();
        while let Some(event) = events.recv().await {
            let mapped = match event {
                FacadeEvent::Notification(note) if note.method == MCP_SERVER_FAILED_METHOD => {
                    let Some(message) = reports.failed(&note.params) else { continue };
                    RuntimeEvent::Diagnostic { message, during_stop: stopping.load(Ordering::SeqCst), stderr: false }
                }
                FacadeEvent::Notification(mut note) => {
                    // `codebot/historyTurn`: the finished turn goes to the history store before its `turn/completed`.
                    if note.method == "codebot/historyTurn" {
                        let thread = note.params.get("threadId").and_then(Value::as_str).unwrap_or_default().to_string();
                        if let Some(history) = &sink.history
                            && !thread.is_empty()
                            && !lock(&sink.no_history).contains(&thread)
                        {
                            let fragment = json!({
                                "turnId": note.params["turnId"],
                                "status": note.params["status"],
                                "startedAt": note.params["startedAt"],
                                "items": note.params.get("items").cloned().unwrap_or_else(|| json!([])),
                                "complete": true,
                            });
                            if let Err(error) = history.append(thread.clone(), fragment).await {
                                let message = format!("ACP history persistence failed: {error}");
                                let diagnostic = RuntimeEvent::Diagnostic {
                                    message: codebot_runtime::redaction::redact_text(&message),
                                    during_stop: stopping.load(Ordering::SeqCst),
                                    stderr: false,
                                };
                                if out.send(diagnostic).is_err() {
                                    break;
                                }
                                unsaved.insert(thread);
                            }
                        }
                        continue;
                    }
                    if note.method == "turn/completed"
                        && let Some(thread) = note.params.get("threadId").and_then(Value::as_str).map(str::to_string)
                        && unsaved.remove(&thread)
                        && let Some(turn) = note.params.get_mut("turn").and_then(Value::as_object_mut)
                    {
                        turn.insert("status".into(), json!("failed"));
                    }
                    lock(&turns).note(&note.method, &note.params);
                    RuntimeEvent::Notification { method: note.method, params: note.params }
                }
                FacadeEvent::Request { id, method, params } => RuntimeEvent::Request { id: Value::from(id), method, params },
                FacadeEvent::RequestCancelled { id, provider_stopped_waiting } => {
                    RuntimeEvent::RequestCancelled { id: Value::from(id), provider_stopped_waiting }
                }
                FacadeEvent::Diagnostic(message) => RuntimeEvent::Diagnostic {
                    message: codebot_runtime::redaction::redact_text(&message),
                    during_stop: stopping.load(Ordering::SeqCst),
                    stderr: true,
                },
                FacadeEvent::Exit { message, detail, by_client } => {
                    running.store(false, Ordering::SeqCst);
                    RuntimeEvent::Exit { message, detail: if by_client { None } else { detail }, process_exit: !by_client }
                }
            };
            if out.send(mapped).is_err() {
                break;
            }
        }
    });
}

#[async_trait]
impl RuntimeClient for AcpFacadeRuntimeClient {
    fn provider(&self) -> &str {
        &self.spec.provider
    }

    /// `contextCompaction`, `compactsItself`, `provisionalAnswers` and `turnContext` of the TS adapter.
    fn capabilities(&self) -> Capabilities {
        let flag = |name: &str| flavor_flag(self.flavor, name) == Value::Bool(true);
        let compaction = match flavor_value(self.flavor, "contextCompaction").as_str() {
            Some("handoff") => ContextCompaction::Handoff,
            _ => ContextCompaction::Unsupported,
        };
        Capabilities {
            provider: self.spec.provider.clone(),
            context_compaction: Some(compaction),
            compacts_itself: flag("compactsItself"),
            provisional_answers: flag("streamAnswerBeforePromptReturns") && !flag("promptOpenForBackgroundTasks"),
            turn_context: true,
            ..Capabilities::default()
        }
    }

    fn processes(&self) -> Vec<ClientProcess> {
        ClientProcess::shared(lock(&self.facade).as_ref().and_then(AcpFacade::pid))
    }

    fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// `start()`: the agent process and its facade (on the caller's runtime: the client's I/O runtime).
    fn start(&self) -> Result<(), String> {
        if self.running() {
            return Ok(());
        }
        // The runtime makes a new client for each start (`#startClient`); a client starts once.
        let Some(out) = lock(&self.sender).take() else {
            return Err(format!("{} cannot start again.", self.spec.label));
        };
        *lock(&self.requests_out) = Some(out.clone());
        let spec = &self.spec;
        if let Some(refused) = &spec.extras.refused_start {
            *lock(&self.sender) = Some(out);
            *lock(&self.requests_out) = None;
            return Err(refused.clone());
        }
        let (executable, args, prepared) = match &spec.confine {
            Some(confine) => {
                let target =
                    cli_spawn_target(&spec.executable, &spec.args, Platform::current(), std::env::var("ComSpec").ok().as_deref());
                let confined = (confine.0)(target)?;
                (confined.command, confined.args, Some(confined.windows_verbatim))
            }
            None => (spec.executable.clone(), spec.args.clone(), None),
        };
        let lost_turns_command = if spec.extras.lost_turns {
            let arguments = codebot_providers::acp_flavor::hermes_discard_args(codebot_providers::acp_facade::SESSION_ID_ARGUMENT);
            let target = cli_spawn_target(&spec.executable, &arguments, Platform::current(), std::env::var("ComSpec").ok().as_deref());
            let target = match &spec.confine {
                Some(confine) => (confine.0)(target)?,
                None => target,
            };
            Some(codebot_providers::acp_facade::RunCommand {
                executable: target.command,
                args: target.args,
                windows_verbatim: target.windows_verbatim,
            })
        } else {
            None
        };
        let config = AcpConfig {
            executable,
            args,
            extra_env: spec.env.clone(),
            label: spec.label.clone(),
            request_timeout: spec.request_timeout,
            prepared,
        };
        let (client, client_events) = AcpClient::with_cause_line(config, spec.confine.as_ref().and_then(|confine| confine.1));
        let mut options = self.options();
        options.lost_turns_command = lost_turns_command;
        let (facade, facade_events) = AcpFacade::with_options(client.clone(), client_events, self.flavor, options);
        self.stopping.store(false, Ordering::SeqCst);
        self.running.store(true, Ordering::SeqCst);
        let sink = HistorySink { history: self.history.clone(), no_history: Arc::clone(&self.no_history) };
        let (turns, reports) = (Arc::clone(&self.turns), Arc::clone(&self.reports));
        forward(facade_events, out, turns, Arc::clone(&self.running), Arc::clone(&self.stopping), sink, reports);
        // `inProcessAgent`: the OpenCode server agent runs in this process, on an in-memory stream.
        if let Some(connection) = &spec.extras.opencode_remote {
            let (client_side, agent_side) = tokio::io::duplex(1 << 20);
            let (client_reader, client_writer) = tokio::io::split(client_side);
            let (agent_reader, agent_writer) = tokio::io::split(agent_side);
            codebot_providers::opencode_remote::start(agent_reader, agent_writer, connection);
            client.attach(client_reader, client_writer);
            *lock(&self.facade) = Some(facade);
            return Ok(());
        }
        if let Err(error) = client.start() {
            self.running.store(false, Ordering::SeqCst);
            let facade = facade.clone();
            tokio::spawn(async move { facade.close().await });
            return Err(error.to_string());
        }
        *lock(&self.facade) = Some(facade);
        Ok(())
    }

    async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        let Some(facade) = self.facade() else {
            return Err(ClientFailure::Other("No such provider client.".into()));
        };
        let params = self.with_opencode_turn(method, params)?;
        let turn_thread =
            if method == "turn/start" { params.get("threadId").and_then(Value::as_str).map(str::to_string) } else { None };
        let _opening = turn_thread.as_ref().map(|thread| Opening::new(&self.turns, thread));
        let params = if matches!(method, "turn/start" | "turn/steer") {
            tokio::task::spawn_blocking(move || with_fitted_pictures(params))
                .await
                .map_err(|error| ClientFailure::Other(error.to_string()))?
        } else {
            params
        };
        let prepared = if matches!(method, "thread/start" | "thread/resume" | "codebot/historyFragments") {
            Some(self.prepare(method, params.clone()).await?)
        } else {
            None
        };
        let params = match &prepared {
            Some(prepared) => self.with_agent_environment(prepared.params.clone()),
            None => self.with_agent_environment(params),
        };
        let answer = facade.request_with_timeout(method, &params, timeout).await;
        if let Some(prepared) = prepared {
            if let Ok(opened) = &answer
                && self.tools_not_loaded(&prepared)
            {
                let id = opened["thread"]["id"].as_str().unwrap_or_default().to_string();
                self.settle(prepared, None);
                let _ = self.release_thread(&id, false).await;
                return Err(ClientFailure::Other(text_with("error.provider.acpMcpNotLoaded", &[("provider", Param::Text(&self.spec.label))])));
            }
            self.settle(prepared, answer.as_ref().ok());
        }
        let result = answer.map_err(|error| facade_failure(error, method, &self.spec.label))?;
        if let Some(thread) = turn_thread
            && let Some(turn) = result.get("turn").and_then(|turn| turn.get("id")).map(id_text)
        {
            lock(&self.turns).note_started(&thread, &turn);
        }
        if matches!(method, "thread/start" | "thread/resume")
            && let Some(thread) = result.get("thread").and_then(|thread| thread.get("id")).and_then(Value::as_str)
        {
            lock(&self.open_threads).insert(thread.to_string());
        }
        if matches!(method, "initialize" | "model/list") {
            self.read_capabilities(&facade).await;
        }
        Ok(if method == "model/list" { self.with_opencode_names(result) } else { result })
    }

    /// ACP agents get their notifications from the facade (the cancel of `turn/interrupt`).
    fn notify(&self, _method: &str, _params: Option<Value>) {}

    fn respond(&self, id: &Value, result: Value) {
        let waiting = lock(&self.tool_requests).waiting.remove(&id_text(id));
        if let Some(answer) = waiting {
            let _ = answer.send(Ok(result));
            return;
        }
        if let Some(facade) = self.facade() {
            let _ = facade.respond(&id_text(id), &result);
        }
    }

    /// A tool call through the bridge fails with the app's message; a question that the app cannot answer is
    /// declined.
    fn respond_error(&self, id: &Value, _code: i64, message: &str, _data: Option<Value>) {
        let waiting = lock(&self.tool_requests).waiting.remove(&id_text(id));
        if let Some(answer) = waiting {
            let _ = answer.send(Err(message.to_string()));
            return;
        }
        self.respond(id, json!({}));
    }

    fn take_request_options(&self, id: &Value) -> RequestOptions {
        lock(&self.tool_requests).options.remove(&id_text(id)).unwrap_or_default()
    }

    /// `stop()`: the open threads are forgotten, then the facade closes (its agent stops and its event stream ends).
    async fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.running.store(false, Ordering::SeqCst);
        lock(&self.open_threads).clear();
        self.close_bridge().await;
        let facade = lock(&self.facade).take();
        if let Some(facade) = facade {
            facade.close().await;
        }
        *lock(&self.requests_out) = None;
    }

    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        lock(&self.events).take()
    }

    fn members(&self) -> ClientMembers {
        ClientMembers {
            read_history: true,
            release_thread: true,
            wakes_after_background_work: true,
            mcp_tools_fixed_at_start: flavor_flag(self.flavor, "mcpToolsFixedAtStart") == Value::Bool(true),
            catalog_as_mcp_tools: true,
            session_mcp_server_name: true,
            context_window: self.spec.extras.opencode.is_some(),
            ..ClientMembers::default()
        }
    }

    fn context_window(&self, external_thread_id: &str) -> Option<u64> {
        let endpoints = &self.spec.extras.opencode.as_ref()?.endpoints;
        let model = lock(&self.thread_models).get(external_thread_id).cloned()?;
        codebot_providers::opencode_config::custom_endpoint_context_window(&model, endpoints)
    }

    /// `canReleaseProcess`: no thread is open, or no work goes on in the background and the agent can open the
    /// sessions again.
    fn can_release_process(&self) -> Option<bool> {
        if lock(&self.open_threads).is_empty() {
            return Some(true);
        }
        Some(!self.runs_background_work() && self.reopens.load(Ordering::SeqCst))
    }

    fn runs_background_work(&self) -> bool {
        self.facade().is_some_and(|facade| facade.runs_background_work())
    }

    async fn wakes_after_background_work(&self, thread_id: &str) -> Result<bool, ClientFailure> {
        Ok(self.facade().is_some_and(|facade| facade.wakes_after_background_work(thread_id)))
    }

    fn mcp_tools_fixed_at_start(&self, _external_thread_id: &str) -> bool {
        flavor_flag(self.flavor, "mcpToolsFixedAtStart") == Value::Bool(true)
    }

    fn catalog_as_mcp_tools(&self, _model: &str) -> bool {
        flavor_flag(self.flavor, "catalogAsMcpTools") == Value::Bool(true)
    }

    fn runs_turn(&self, external_thread_id: &str, turn_id: &str) -> Option<bool> {
        let turns = lock(&self.turns);
        let active = turns.active.get(external_thread_id).is_some_and(|active| active == turn_id);
        Some(active || turns.opening.contains_key(external_thread_id))
    }

    /// `acpMcpServerName(config, ownMcpServerNames(cwd), flavor.mcpServerName)`.
    fn session_mcp_server_name(&self, config: &Value, workspace: Option<&str>) -> Option<String> {
        let own = self.own_mcp_server_names(workspace.unwrap_or_default());
        let form = McpForm { grok_names: self.flavor == Flavor::Grok, ..McpForm::default() };
        Some(acp_mcp_server_name(config, &own, &form))
    }

    fn image_input(&self, _external_thread_id: &str) -> bool {
        self.image_input.load(Ordering::SeqCst)
    }

    /// `releaseThread`: the facade ends the thread's turn context and its ACP session.
    async fn release_thread(&self, thread_id: &str, _resumes: bool) -> Result<(), ClientFailure> {
        self.reports.closed(thread_id);
        self.close_thread_bridge(thread_id);
        lock(&self.open_threads).remove(thread_id);
        if !self.running() {
            return Ok(());
        }
        self.request("codebot/releaseThread", json!({ "threadId": thread_id }), None).await.map(|_| ())
    }

    /// `readHistory`: the app's history store, filled from the agent's replay when it is not complete.
    async fn read_history(&self, request: Value) -> Result<Value, ClientFailure> {
        let Some(history) = self.history.clone() else { return self.replay_history(request).await };
        // `readHistory` with the app's store (a durable replay): a complete stored history is read as it is; else the
        // agent's replay is stored first, then the store is read.
        let provider_only = request.get("providerOnly") == Some(&Value::Bool(true));
        let complete = history.complete(request.clone()).await.map_err(ClientFailure::Other)?;
        let mut stored = request.clone();
        if let Some(record) = stored.as_object_mut() {
            record.remove("providerOnly");
        }
        if complete {
            if provider_only {
                return Ok(json!([]));
            }
            return history.read(stored).await.map(Value::Array).map_err(ClientFailure::Other);
        }
        let thread_id = request.get("threadId").and_then(Value::as_str).unwrap_or_default().to_string();
        let replayed = self.replay_history(request).await?;
        let fragments = replayed.as_array().cloned().unwrap_or_default();
        for fragment in &fragments {
            history.append(thread_id.clone(), fragment.clone()).await.map_err(ClientFailure::Other)?;
        }
        if provider_only && fragments.is_empty() {
            return Ok(json!([]));
        }
        history.read(stored).await.map(Value::Array).map_err(ClientFailure::Other)
    }
}

impl AcpFacadeRuntimeClient {
    /// `readHistory` without the app's history store: the agent's replay of the session (`session/load`), newest turn
    /// first; a session that the agent no longer has gives no fragment.
    async fn replay_history(&self, request: Value) -> Result<Value, ClientFailure> {
        let Some(cwd) = request.get("cwd").and_then(Value::as_str).filter(|cwd| !cwd.is_empty()) else {
            return Ok(json!([]));
        };
        self.request("initialize", json!({ "clientInfo": { "name": "codebot", "title": "CodeBot", "version": "0.1.0" } }), None)
            .await?;
        let replay = self
            .request(
                "codebot/historyFragments",
                json!({
                    "threadId": request.get("threadId").cloned().unwrap_or(Value::Null),
                    "cwd": cwd,
                    "items": request.get("items").cloned().unwrap_or(Value::Null),
                    "dynamicTools": [],
                }),
                None,
            )
            .await;
        match replay {
            Ok(replay) => Ok(replay.get("fragments").filter(|fragments| fragments.is_array()).cloned().unwrap_or(json!([]))),
            Err(failure) if failure.message().contains("ACP session not found") => Ok(json!([])),
            Err(failure) => Err(failure),
        }
    }
}

/// The client of a provider served by the facade (see [`facade_spec`]).
pub fn create(
    provider: &str,
    cli: &cli::CliInfo,
    request_timeout: Duration,
    context: &dyn ProviderContext,
) -> Option<Arc<dyn RuntimeClient>> {
    facade_spec(provider, cli, request_timeout, context).map(|spec| {
        let history = if spec.profile_generation { None } else { context.history(provider) };
        client(spec, context.mcp_servers(), history)
    })
}

/// `createProfileClient` of the ACP drivers: the facade with `profileGeneration`, without the user's MCP servers and
/// the history store.
pub fn create_profile(
    provider: &str,
    cli: &cli::CliInfo,
    request_timeout: Duration,
    context: &dyn ProviderContext,
) -> Option<Arc<dyn RuntimeClient>> {
    facade_spec_for(provider, cli, request_timeout, context, true).map(|mut spec| {
        spec.profile_generation = true;
        Arc::new(AcpFacadeRuntimeClient::new(spec)) as Arc<dyn RuntimeClient>
    })
}

/// `GROK_NON_MEDIA_TOOLS`: the tools that a client for pictures and videos does not get.
const GROK_NON_MEDIA_TOOLS: [&str; 22] = [
    "run_terminal_command",
    "read_file",
    "search_replace",
    "write",
    "list_dir",
    "grep",
    "kill_command_or_subagent",
    "get_command_or_subagent_output",
    "todo_write",
    "scheduler_create",
    "scheduler_delete",
    "scheduler_list",
    "monitor",
    "search_tool",
    "use_tool",
    "workflow",
    "enter_plan_mode",
    "exit_plan_mode",
    "ask_user_question",
    "send_feedback",
    "web_search",
    "web_fetch",
];

/// The start of a client for pictures and videos. `--permission-mode default`: Grok asks before a tool also when the
/// person's own Grok settings approve all tools, and only a media tool gets the answer yes.
fn grok_media_args() -> Vec<String> {
    let denied = GROK_NON_MEDIA_TOOLS.iter().chain(&["mcp__*"]).flat_map(|tool| ["--deny", tool]);
    let options = ["--no-auto-update", "--permission-mode", "default", "--no-subagents", "--disable-web-search"];
    options.into_iter().chain(denied).chain(["agent", "stdio"]).map(str::to_string).collect()
}

/// `createMediaClient` of the Grok driver: a one-shot client whose only tools make pictures and videos.
pub fn create_grok_media(cli: &cli::CliInfo, request_timeout: Duration, context: &dyn ProviderContext) -> Option<Arc<dyn RuntimeClient>> {
    facade_spec_for("grok", cli, request_timeout, context, true).map(|mut spec| {
        spec.args = grok_media_args();
        spec.profile_generation = true;
        spec.extras.media_generation = true;
        Arc::new(AcpFacadeRuntimeClient::new(spec)) as Arc<dyn RuntimeClient>
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_started_turn_that_already_completed_is_not_active_again() {
        let mut turns = Turns::default();
        turns.note("turn/started", &json!({ "threadId": "t", "turn": { "id": "1" } }));
        assert_eq!(turns.active.get("t").map(String::as_str), Some("1"));
        turns.note("turn/completed", &json!({ "threadId": "t", "turn": { "id": "1" } }));
        turns.note_started("t", "1");
        assert!(turns.active.is_empty());
        turns.note_started("t", "2");
        assert_eq!(turns.active.get("t").map(String::as_str), Some("2"));
    }

    #[test]
    fn a_grok_client_for_pictures_asks_and_has_no_other_tools() {
        let args = grok_media_args().join(" ");
        assert!(args.contains("--permission-mode default"), "{args}");
        for tool in ["run_terminal_command", "read_file", "write", "web_fetch", "use_tool", "mcp__*"] {
            assert!(args.contains(&format!("--deny {tool}")), "{tool}: {args}");
        }
        assert!(args.ends_with("agent stdio"), "{args}");
    }

    /// Before, any Grok configuration file kept all four features on.
    #[test]
    fn grok_features_that_the_user_did_not_set_are_off() {
        let home = tempfile::tempdir().unwrap();
        let off = |variables: &[(&str, &str)]| {
            let get = |name: &str| variables.iter().find(|(known, _)| *known == name).map(|(_, value)| value.to_string());
            let names: Vec<String> = grok_feature_environment(get, home.path()).into_iter().map(|(name, _)| name).collect();
            names.join(" ")
        };
        let all = "GROK_FEEDBACK_ENABLED GROK_WORKFLOWS GROK_TURN_SUMMARY GROK_CLAUDE_SKILLS_ENABLED";
        assert_eq!(off(&[]), all);
        let config = home.path().join("config.toml");
        std::fs::write(&config, "[cli]\nchannel = \"stable\"\n").unwrap();
        assert_eq!(off(&[]), all);
        std::fs::write(&config, "[features]\nturn_summary = true\n[compat.claude]\nskills = false\n").unwrap();
        assert_eq!(off(&[]), "GROK_FEEDBACK_ENABLED GROK_WORKFLOWS");
        assert_eq!(off(&[("GROK_WORKFLOWS", "1"), ("GROK_CONFIG", r#"{"features":{"feedback":true}}"#)]), "");
        std::fs::write(&config, "[features").unwrap();
        assert_eq!(off(&[]), "", "a file that cannot be read changes nothing");
    }

    #[test]
    fn a_large_picture_is_made_smaller_for_the_model() {
        let folder = tempfile::tempdir().unwrap();
        let write = |name: &str, width: u32, height: u32| {
            let mut seed = 7_u32;
            let noise = image::RgbImage::from_fn(width, height, |_, _| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                image::Rgb([(seed >> 8) as u8, (seed >> 16) as u8, (seed >> 24) as u8])
            });
            let path = folder.path().join(name);
            noise.save(&path).unwrap();
            path.to_string_lossy().into_owned()
        };
        let (large, small) = (write("large.png", 2_600, 400), write("small.png", 60, 40));
        let input = json!([
            { "type": "text", "text": "Look" },
            { "type": "localImage", "path": large },
            { "type": "localImage", "path": small },
            { "type": "localImage", "path": "/missing.png" },
        ]);
        let mut fitted = with_fitted_pictures(json!({ "input": input }));
        let data = fitted["input"][1]["data"].take();
        assert_eq!(fitted["input"][1], json!({ "type": "preparedImage", "path": large, "mimeType": "image/png", "data": null }));
        for index in [0, 2, 3] {
            assert_eq!(fitted["input"][index], input[index]);
        }
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data.as_str().unwrap()).unwrap();
        let picture = image::load_from_memory(&bytes).unwrap();
        assert_eq!((picture.width(), picture.height()), (2_048, 315));
    }

    #[test]
    fn host_failures_keep_their_kind() {
        let timeout = facade_failure(
            ClientError::Rpc(RpcError::Timeout { provider: "x".into(), method: "model/list".into() }),
            "model/list",
            "kimi",
        );
        assert_eq!(timeout.message(), "kimi request timed out: model/list");
        let busy = facade_failure(ClientError::SessionBusy, "turn/start", "kimi");
        assert_eq!(busy, ClientFailure::SessionBusy("kimi still finishes a stopped turn. Try again in a moment.".into()));
        let conflict = facade_failure(ClientError::SettingsConflict("x".into()), "turn/start", "OpenCode");
        assert_eq!(conflict, ClientFailure::SettingsConflict("x".into()));
        let not_offered = facade_failure(ClientError::ModelNotOffered("x".into()), "turn/start", "Cursor");
        assert_eq!(not_offered, ClientFailure::ModelNotOffered("x".into()));
        let refused = facade_failure(ClientError::SignIn("The key is refused.".into()), "initialize", "Gemini");
        assert_eq!(refused, ClientFailure::SignIn("The key is refused.".into()));
        let active = facade_failure(ClientError::TurnActive("x".into()), "turn/start", "kimi");
        assert_eq!(active.message(), "kimi is in a turn that it started itself.");
        let remote = |code: i64, message: &str| {
            let data = Some(json!({ "errorName": "ServiceUnavailableError" }));
            facade_failure(ClientError::Rpc(RpcError::Remote { code, message: message.into(), data }), "initialize", "opencode")
        };
        for (code, message) in [(AUTH_REQUIRED, "Sign in first."), (-32_603, OPENCODE_INTERNAL_FAILURE)] {
            let kept = remote(code, message);
            assert!(matches!(&kept, ClientFailure::Rpc { code: kept, data: Some(_), .. } if *kept == code), "{kept:?}");
        }
        assert_eq!(remote(-32_603, "Broken.").message(), "Broken.");
        assert!(matches!(remote(-32_603, "Broken."), ClientFailure::Other(_)));
    }

    #[test]
    fn cursor_runs_as_cursor_agent_acp_behind_the_facade() {
        struct Context;
        impl ProviderContext for Context {
            fn agent_environment(&self) -> Vec<(String, String)> {
                vec![("DISPLAY".into(), ":1".into())]
            }
        }
        let cli = cli::CliInfo {
            executable: "/bin/cursor-agent".into(),
            version: "2026.01.02-abcdef1".into(),
            source: cli::CliSource::System,
            launch_path: Some("/opt/bin".into()),
            incomplete: false,
        };
        let spec = facade_spec("cursor", &cli, Duration::from_secs(30), &Context).expect("cursor has a facade");
        assert_eq!(spec.args, vec!["acp".to_string()]);
        assert_eq!(spec.flavor, "cursor");
        assert_eq!(spec.executable, "/bin/cursor-agent");
        assert_eq!(
            spec.env,
            vec![("PATH".to_string(), "/opt/bin".to_string()), ("DISPLAY".to_string(), ":1".to_string())]
        );
        assert_eq!(spec.sign_in_message, "Sign in with Cursor or set CURSOR_API_KEY to use Cursor.");
        assert!(spec.kimi.is_none());
    }

    #[test]
    fn only_kimi_goes_to_the_facade() {
        struct Context;
        impl ProviderContext for Context {}
        let cli = cli::CliInfo {
            executable: "/bin/kimi".into(),
            version: "2.1.0".into(),
            source: cli::CliSource::System,
            launch_path: Some("/opt/bin".into()),
            incomplete: false,
        };
        let spec = facade_spec("kimi", &cli, Duration::from_secs(30), &Context).expect("kimi has a facade");
        assert_eq!(spec.args, vec!["acp".to_string()]);
        assert_eq!(
            spec.env,
            vec![("PATH".to_string(), "/opt/bin".to_string()), ("KIMI_CLI_NO_AUTO_UPDATE".to_string(), "1".to_string())]
        );
        assert_eq!(spec.kimi, Some(KimiReaders { python: false, sign_in_check: false, agent_environment: Vec::new() }));
        for other in ["acp", "claude", "pi", "muse"] {
            assert!(facade_spec(other, &cli, Duration::from_secs(30), &Context).is_none(), "{other}");
        }
        let grok = facade_spec("grok", &cli, Duration::from_secs(30), &Context).expect("grok has a facade");
        assert_eq!(grok.args, ["--no-auto-update", "--permission-mode", "default", "agent", "stdio"]);
        assert_eq!(grok.flavor, "grok");
        assert!(grok.env.contains(&("GROK_OAUTH2_REFERRER".to_string(), "codebot".to_string())));
        assert!(grok.authenticate.is_some());
    }

    #[test]
    fn antigravity_goes_to_the_facade() {
        struct Context;
        impl ProviderContext for Context {}
        let cli = cli::CliInfo {
            executable: "/bin/agy".into(),
            version: "1.5.11".into(),
            source: cli::CliSource::System,
            launch_path: None,
            incomplete: false,
        };
        let spec = facade_spec("antigravity", &cli, Duration::from_secs(30), &Context).expect("antigravity has a facade");
        assert_eq!(spec.flavor, "antigravity");
        assert_eq!(spec.args[0], "acp");
        assert!(spec.args[1].starts_with("--gemini-dir="));
        assert_eq!(spec.args[2], "--app-data-dir=antigravity-acp");
        assert!(spec.env.contains(&("AGY_CLI_DISABLE_AUTO_UPDATE".to_string(), "true".to_string())));
        assert_eq!(spec.sign_in_message, "Sign in with Google to use Gemini.");
        let options = AcpFacadeRuntimeClient::new(spec).options();
        assert_eq!(options.authenticate, None);
        assert_eq!(options.session_meta, Some(json!({"antigravity": {"disabledTools": ["schedule", "run_workflow"]}})));
    }
}
