//! The ACP drivers of OpenCode, Cline, Hermes, Devin, GitHub Copilot and Mistral Vibe (`provider-drivers.ts`): the
//! facade spec of each client and profile client, with the CLI arguments and variables, the confined start of a
//! Workspace only agent (the provider's state folders), and the provider options (Cline's free models and encoded
//! model ids, the Hermes sign-in check, settings file and lost turns, the OpenCode settings, Go key and custom
//! endpoints).
//!
//! The OpenCode server setting (`openCodeServer`) gives [`opencode_remote_spec`] (`openCodeRemoteClient`): the
//! in-process agent of `codebot_providers::opencode_remote` in place of the CLI.
//!
//! Not here: the Windows shell of OpenCode.
//!
//! Owner: AGENT-PROV.
use super::acp_client::{Confine, FacadeSpec, OpenCodeExtras, SpecExtras};
use super::confinement::{self as confined, Env, ProcessConfinement};
use super::{ProviderContext, cli};
use crate::texts::text;
use codebot_providers::opencode_config::{self, ConfigBase};
use std::path::Path;
use std::time::Duration;

const CLINE_ENV: [(&str, &str); 2] = [("CLINE_SESSION_BACKEND_MODE", "local"), ("CLINE_NO_AUTO_UPDATE", "1")];
const COPILOT_ENV: [(&str, &str); 1] = [("COPILOT_AUTO_UPDATE", "false")];
const MISTRAL_ENV: [(&str, &str); 2] = [("VIBE_ENABLE_TELEMETRY", "false"), ("VIBE_EXPERIMENTAL_ENABLE_MODEL_CATALOG", "true")];
const HERMES_SETUP_METHOD: &str = "hermes-setup";

fn pairs(values: &[(&str, &str)]) -> Vec<(String, String)> {
    values.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect()
}

fn current_dir() -> String {
    std::env::current_dir().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The `argv` and the fixed `env` of a driver.
pub fn launch(provider: &str) -> Option<(Vec<String>, Vec<(String, String)>)> {
    let argv = |values: &[&str]| values.iter().map(|value| value.to_string()).collect::<Vec<_>>();
    Some(match provider {
        "opencode" => (argv(&["acp"]), Vec::new()),
        "cline" => (argv(&["--acp"]), pairs(&CLINE_ENV)),
        "hermes" => (argv(&["acp"]), Vec::new()),
        "devin" => (argv(&["acp"]), Vec::new()),
        "copilot" => (argv(&["--acp", "--no-auto-update"]), pairs(&COPILOT_ENV)),
        "mistral" => (Vec::new(), pairs(&MISTRAL_ENV)),
        _ => return None,
    })
}

fn sign_in_message(provider: &str, custom_endpoints: usize) -> String {
    match provider {
        "opencode" => opencode_config::opencode_sign_in_message(custom_endpoints),
        "cline" => text("error.provider.clineSignIn"),
        "hermes" => text("error.provider.hermesSignIn"),
        "devin" => text("error.provider.devinSignIn"),
        "copilot" => text("error.provider.copilotSignIn"),
        _ => text("error.provider.mistralSignIn"),
    }
}

/// The confined start of a Workspace only agent: the provider's state paths, read at each start.
fn confine(provider: &str, confinement: ProcessConfinement, seen: Vec<(String, String)>) -> Confine {
    let provider = provider.to_string();
    Confine::new(confinement, move || {
        let env = Env(&seen);
        match provider.as_str() {
            "opencode" => confined::opencode_state_paths(&env),
            "cline" => confined::with_state_folders(confined::cline_state_paths(&env)),
            "hermes" => confined::prepare_hermes(&env),
            "devin" => confined::with_state_folders(confined::devin_state_paths(&env)),
            "copilot" => confined::with_state_folders(confined::copilot_state_paths(&env)),
            _ => confined::with_state_folders(confined::mistral_state_paths(&env)),
        }
    })
}

/// The facade spec of `provider` (`createClient`, or `createProfileClient` with `profile`), `None` for a provider
/// that is not one of these drivers.
pub fn spec(
    provider: &str,
    cli: &cli::CliInfo,
    request_timeout: Duration,
    context: &dyn ProviderContext,
    profile: bool,
    confinement: Option<ProcessConfinement>,
) -> Option<FacadeSpec> {
    if provider == "opencode"
        && let Some(server) = context.opencode_server()
    {
        return Some(opencode_remote_spec(cli, request_timeout, context, profile, confinement.is_some(), server));
    }
    let (args, fixed) = launch(provider)?;
    let agent_environment = if profile { Vec::new() } else { context.agent_environment() };
    let mut env = cli::cli_path_environment(cli);
    env.extend(fixed);
    let mut extras = SpecExtras::default();
    let mut endpoints = 0;
    match provider {
        "opencode" => {
            let custom = context.custom_providers("opencode");
            endpoints = custom.len();
            let key = context.api_key("opencode");
            let mut seen: codebot_providers::kimi::Env = codebot_bridge::process::environment().collect();
            seen.extend(agent_environment.iter().cloned());
            if !profile {
                env.extend(agent_environment.iter().cloned());
            }
            if cli.source == cli::CliSource::Managed {
                env.push(("OPENCODE_DISABLE_AUTOUPDATE".into(), "1".into()));
            }
            if !profile {
                let state = context.provider_state_directory();
                env.extend(opencode_config::opencode_agent_defaults_env(state.as_deref(), &seen, &cli.version, confinement.is_some()));
            }
            let base = if profile { ConfigBase::Profile } else { ConfigBase::Agent };
            env.extend(opencode_config::opencode_config_env(base, &custom, key.as_deref()));
            if confinement.is_some() {
                env.extend(confined::opencode_confined_env());
            }
            // Only the turns of a custom endpoint model get the endpoint's silence limit (the facade reads the turn's
            // `codebotOpenCode.endpoint`); the other models keep the flavor's.
            extras.opencode = Some(OpenCodeExtras {
                agent_environment: if profile { std::sync::Arc::new(Vec::new) } else { context.agent_environment_reader(super::AgentGitConfig::Parameters) },
                api_key: context.api_key_reader("opencode"),
                endpoints: custom,
                serves_model: if profile { None } else { context.serves_model() },
            });
        }
        "cline" => {
            env.extend(agent_environment.iter().cloned());
            extras.additional_models = Some(codebot_providers::cline_models::ClineModels::default());
            extras.encodes_model_ids = true;
        }
        "hermes" => {
            let mut seen = agent_environment.clone();
            if profile {
                seen.clear();
            }
            env.extend(hermes_settings_environment(&Env(&seen), context.provider_state_directory().as_deref()));
            env.extend(agent_environment.iter().cloned());
            extras.signed_out_when_only_method = Some(HERMES_SETUP_METHOD.into());
            extras.lost_turns = !profile;
        }
        "copilot" => {
            env.extend(agent_environment.iter().cloned());
            if confinement.is_some() {
                env.extend(confined::copilot_confined_env());
            }
        }
        _ => env.extend(agent_environment.iter().cloned()),
    }
    Some(FacadeSpec {
        provider: provider.into(),
        label: super::drivers::provider_name(provider).into(),
        flavor: provider.into(),
        executable: cli.executable.clone(),
        args,
        env,
        discovery_cwd: current_dir(),
        request_timeout,
        turn_stall: None,
        allow_no_models: false,
        no_models_when_signed_out: matches!(provider, "devin" | "copilot"),
        sign_in_message: sign_in_message(provider, endpoints),
        kimi: None,
        authenticate: None,
        profile_generation: profile,
        antigravity: None,
        tool_gate: context.tool_gate(),
        confine: confinement.map(|confinement| confine(provider, confinement, agent_environment)),
        own_mcp_server_names: None,
        extras,
    })
}

/// `openCodeRemoteClient(cli, timeout, context, server, workspaceOnly, profileGeneration)`: the facade spec of an
/// OpenCode that runs on a server. `cli.executable` is the server's address (`resolveOpenCodeServerCli`).
fn opencode_remote_spec(
    cli: &cli::CliInfo,
    request_timeout: Duration,
    context: &dyn ProviderContext,
    profile: bool,
    workspace_only: bool,
    server: codebot_providers::opencode_remote::Connection,
) -> FacadeSpec {
    let extras = SpecExtras {
        opencode_remote: Some(server),
        refused_start: (workspace_only && !profile).then(|| text("error.provider.opencodeRemoteWorkspaceOnly")),
        ..SpecExtras::default()
    };
    FacadeSpec {
        provider: "opencode".into(),
        label: super::drivers::provider_name("opencode").into(),
        flavor: "opencode".into(),
        executable: cli.executable.clone(),
        args: Vec::new(),
        env: Vec::new(),
        discovery_cwd: current_dir(),
        request_timeout,
        turn_stall: None,
        allow_no_models: false,
        no_models_when_signed_out: false,
        sign_in_message: text("error.provider.opencodeRemoteNoModels"),
        kimi: None,
        authenticate: None,
        profile_generation: profile,
        antigravity: None,
        tool_gate: context.tool_gate(),
        confine: None,
        own_mcp_server_names: None,
        extras,
    }
}

/// `HERMES_AGENT_SETTINGS`: the settings that the app gives Hermes when the user did not set them.
const HERMES_CODING_CONTEXT: &str = "focus";
const HERMES_DISABLED_TOOLSETS: [&str; 1] = ["browser"];
const HERMES_SYSTEM_MANAGED_DIR: &str = "/etc/hermes";

/// `hermesSettingsEnvironment(env, directory)`: a managed settings folder (`HERMES_MANAGED_DIR`) with the app's agent
/// settings that the user's `config.yaml` does not set.
pub fn hermes_settings_environment(env: &Env<'_>, directory: Option<&Path>) -> Vec<(String, String)> {
    let Some(directory) = directory else { return Vec::new() };
    let managed = env.0.iter().rev().find(|(name, _)| name == "HERMES_MANAGED_DIR").map(|(_, value)| value.clone()).or_else(|| std::env::var("HERMES_MANAGED_DIR").ok());
    if managed.is_some_and(|value| !value.trim().is_empty()) || Path::new(HERMES_SYSTEM_MANAGED_DIR).exists() {
        return Vec::new();
    }
    let Some(agent) = unset_agent_settings(&Path::new(&confined::hermes_home(env)).join("config.yaml")) else { return Vec::new() };
    if agent.is_empty() {
        return Vec::new();
    }
    let mut root = serde_yaml_ng::Mapping::new();
    root.insert("agent".into(), serde_yaml_ng::Value::Mapping(agent));
    let Ok(content) = serde_yaml_ng::to_string(&serde_yaml_ng::Value::Mapping(root)) else { return Vec::new() };
    use sha2::Digest;
    let hash = format!("{:x}", sha2::Sha256::digest(content.as_bytes()));
    let folder = directory.join("hermes-settings").join(&hash[..16]);
    let path = folder.join("config.yaml");
    if !path.exists() {
        confined::make_private_folder(&folder);
        let temporary = folder.join(format!("config.yaml.{}.tmp", std::process::id()));
        if std::fs::write(&temporary, &content).and_then(|()| std::fs::rename(&temporary, &path)).is_err() {
            tracing::warn!("CodeBot could not write the Hermes settings.");
            return Vec::new();
        }
    }
    vec![("HERMES_MANAGED_DIR".into(), folder.to_string_lossy().into_owned())]
}

fn unset_agent_settings(path: &Path) -> Option<serde_yaml_ng::Mapping> {
    let user = match std::fs::read_to_string(path) {
        Ok(text) => serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&text).ok()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_yaml_ng::Value::Null,
        Err(_) => return None,
    };
    let user = match user {
        serde_yaml_ng::Value::Null => serde_yaml_ng::Mapping::new(),
        serde_yaml_ng::Value::Mapping(map) => map,
        _ => return None,
    };
    let agent = match user.get("agent") {
        None | Some(serde_yaml_ng::Value::Null) => serde_yaml_ng::Mapping::new(),
        Some(serde_yaml_ng::Value::Mapping(map)) => map.clone(),
        Some(_) => return None,
    };
    let mut out = serde_yaml_ng::Mapping::new();
    if !agent.contains_key("coding_context") {
        out.insert("coding_context".into(), HERMES_CODING_CONTEXT.into());
    }
    if !agent.contains_key("disabled_toolsets") {
        let toolsets = HERMES_DISABLED_TOOLSETS.iter().map(|toolset| serde_yaml_ng::Value::from(*toolset)).collect();
        out.insert("disabled_toolsets".into(), serde_yaml_ng::Value::Sequence(toolsets));
    }
    Some(out)
}
