use super::env::{Res, ToolEnv};
use super::host_env::HostEnv;
use super::limits::{self, Limits};
use super::request::ToolRequest;
use crate::dev_servers::{Launch, dev_servers, normalize_page_path, validate_launch};
use crate::project_scripts;
use crate::providers::confinement::{ProcessConfinement, can_confine};
use crate::texts::text;
use codebot_runtime::tools::{ToolError, tool_failure, tool_result};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

pub const DEV_SERVER_TOOLS: [&str; 6] =
    ["dev_server_start", "dev_server_list", "dev_server_logs", "dev_server_stop", "dev_server_restart", "project_scripts"];

const DEFAULT_WAIT_SECONDS: u64 = 15;
const MAX_WAIT_SECONDS: u64 = 60;
const START_LOG_BYTES: usize = 4_000;
const DEFAULT_LOG_BYTES: usize = 16_000;
const MAX_LOG_BYTES: usize = 200_000;
const NO_SANDBOX: &str = "The folder lock of this project is Strict, and this computer has no sandbox for commands, so CodeBot does not start the command. Tell the user, who can run it as a project script.";
const NOT_YOURS: &str = "You have folder limits on this computer, and you did not start this dev server, so you cannot restart it. Ask the user to restart it, or stop it and start it again with codebot.dev_server_start.";

pub fn owns(tool: &str) -> bool {
    DEV_SERVER_TOOLS.contains(&tool)
}

fn argument<'a>(arguments: Option<&'a Value>, key: &str) -> Option<&'a str> {
    arguments?.get(key)?.as_str().map(str::trim).filter(|value| !value.is_empty())
}

fn folder_of(arguments: Option<&Value>, working: Option<&str>) -> Result<String, String> {
    let requested = argument(arguments, "folder");
    let folder = match (requested, working) {
        (Some(folder), _) if Path::new(folder).is_absolute() => folder.to_string(),
        (Some(folder), Some(working)) => Path::new(working).join(folder).display().to_string(),
        (None, Some(working)) => working.to_string(),
        _ => return Err("Your working folder is unknown. Pass folder as an absolute path.".into()),
    };
    if !Path::new(&folder).is_dir() {
        return Err(format!("The folder {folder} does not exist."));
    }
    Ok(folder)
}

fn with_urls(mut info: Value) -> Value {
    let page = info["path"].as_str().unwrap_or_default().to_string();
    let urls: Vec<String> = info["ports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .map(|port| format!("http://localhost:{port}{page}"))
        .collect();
    if let Some(object) = info.as_object_mut() {
        object.insert("urls".into(), json!(urls));
    }
    info
}

struct Call<'a> {
    env: &'a HostEnv,
    request: &'a ToolRequest,
    params: &'a Value,
    sender: &'a str,
    working: Option<&'a str>,
    limits: Option<Limits>,
}

impl Call<'_> {
    fn folder(&self, arguments: Option<&Value>) -> Result<String, String> {
        let folder = folder_of(arguments, self.working)?;
        self.limits.as_ref().map_or(Ok(()), |limits| limits.readable(&folder).map(|_| ()))?;
        Ok(folder)
    }

    /// The agent of a locked project sees its own servers and the servers in its folders.
    fn sees(&self, server: &Value) -> bool {
        let Some(limits) = &self.limits else { return true };
        server["agentId"] == self.sender || server["cwd"].as_str().is_some_and(|cwd| limits.readable(cwd).is_ok())
    }

    fn server_id(&self, arguments: Option<&Value>) -> Result<String, String> {
        let wanted = argument(arguments, "id").ok_or("id is missing.")?;
        dev_servers()
            .find(wanted, self.working)
            .or_else(|| dev_servers().find(wanted, None))
            .filter(|id| dev_servers().info(id).is_some_and(|server| self.sees(&server)))
            .ok_or_else(|| format!("There is no dev server {wanted}. Call codebot.dev_server_list for the ids."))
    }

    /// The sandbox of a command of this agent: none without limits, and none where the computer has no sandbox.
    fn confinement(&self) -> Option<ProcessConfinement> {
        self.limits.as_ref().filter(|_| can_confine()).map(|limits| limits.confinement.clone())
    }

    /// A command in the sandbox starts at once, as does the command of an agent that works without questions. Else the
    /// user decides on a card.
    async fn approve(&self, launch: &Launch) -> Result<(), String> {
        if launch.confinement.is_some() {
            return Ok(());
        }
        if self.limits.as_ref().is_some_and(|limits| limits.confinement.strict) {
            return Err(NO_SANDBOX.into());
        }
        let message = |error: ToolError| error.message();
        let thread_id = self.params.get("threadId").and_then(Value::as_str).unwrap_or_default();
        let reason = if self.limits.is_some() { "status.agent.commandStartWithoutLimits" } else { "status.agent.commandStart" };
        let approval = json!({
            "requestId": self.request.id_json(),
            "agentId": self.sender,
            "threadId": self.env.public_thread_id(self.sender, thread_id).map_err(message)?,
            "turnId": self.params.get("turnId").cloned().unwrap_or(Value::Null),
            "kind": "command",
            "command": launch.command,
            "cwd": launch.cwd,
            "reason": text(reason),
            "grantRoot": null,
            "permissions": null,
        });
        let decision = crate::attention::await_tool_approval(
            self.env.host(),
            self.env.client().map_err(message)?,
            &self.request.to_json(),
            self.request.signal.is_cancelled(),
            &approval,
            false,
            false,
        )
        .await
        .map_err(|error| error.message)?;
        match decision.as_str() {
            "accept" | "acceptForSession" => Ok(()),
            "cancel" => Err("Nobody answered the card, so the command did not start.".into()),
            _ => Err("The user selected Deny, so the command did not start. Do not try again for this request.".into()),
        }
    }

    /// The state of a server after its start, with what its sandbox means for the agent.
    fn started(&self, id: &str, info: Value) -> Value {
        let mut answer = with_urls(info);
        let limits = self.limits.as_ref().filter(|_| dev_servers().launch_of(id).is_some_and(|launch| launch.confinement.is_some()));
        if let (Some(limits), Some(object)) = (limits, answer.as_object_mut()) {
            let reads = if limits.confinement.strict { " It cannot read the other files of the user." } else { "" };
            object.insert(
                "sandbox".into(),
                json!(format!(
                    "The command runs with your folder limits: it can write only in the temporary folders and in {}.{reads} If it cannot work like that, tell the user, who can run it without these limits as a project script.",
                    limits.write_folders()
                )),
            );
        }
        answer
    }
}

pub async fn handle(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str) -> Res<Value> {
    let working = env.agent_working_folder(sender)?;
    let limits = limits::of(env.host(), sender).map_err(ToolError::Failed)?;
    let call = Call { env, request, params, sender, working: working.as_deref(), limits };
    let tool = params.get("tool").and_then(Value::as_str).unwrap_or_default();
    Ok(match run(&call, tool, params.get("arguments")).await {
        Ok(answer) => tool_result(&answer),
        Err(message) => tool_failure(&message),
    })
}

async fn run(call: &Call<'_>, tool: &str, arguments: Option<&Value>) -> Result<Value, String> {
    match tool {
        "dev_server_start" => {
            let folder = call.folder(arguments)?;
            let mut name = argument(arguments, "name").unwrap_or_default().to_string();
            let mut script_id = None;
            let command = match (argument(arguments, "command"), argument(arguments, "script")) {
                (Some(command), _) => command.to_string(),
                (None, Some(script)) => {
                    let scripts = project_scripts::read(&folder)?;
                    let found = project_scripts::find(&scripts, script)
                        .ok_or_else(|| format!("The project has no script {script}. Call codebot.project_scripts."))?;
                    if name.is_empty() {
                        name = found["name"].as_str().unwrap_or_default().to_string();
                    }
                    script_id = found["id"].as_str().map(str::to_string);
                    found["command"].as_str().unwrap_or_default().to_string()
                }
                (None, None) => return Err("Give command or script.".into()),
            };
            let path = match argument(arguments, "path") {
                Some(path) => normalize_page_path(path)?,
                None => None,
            };
            let agent_id = Some(call.sender.to_string());
            let launch = Launch { name, command, cwd: folder, agent_id, script_id, path, confinement: call.confinement() };
            let launch = validate_launch(launch)?;
            if !dev_servers().runs(&launch.command, &launch.cwd) {
                call.approve(&launch).await?;
            }
            let started = dev_servers().start(launch).await?;
            let id = started["id"].as_str().unwrap_or_default().to_string();
            let wait = arguments
                .and_then(|arguments| arguments.get("waitSeconds"))
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_WAIT_SECONDS)
                .min(MAX_WAIT_SECONDS);
            let info = dev_servers().wait_for_port(&id, Duration::from_secs(wait)).await.unwrap_or(started);
            let mut answer = call.started(&id, info);
            if let Some(object) = answer.as_object_mut() {
                object.insert("output".into(), json!(dev_servers().logs(&id, Some(START_LOG_BYTES)).unwrap_or_default()));
                object.insert(
                    "next".into(),
                    json!("It runs in the background. Read more output with codebot.dev_server_logs; stop it with codebot.dev_server_stop when the user does not need it."),
                );
            }
            Ok(answer)
        }
        "dev_server_list" => {
            let all = arguments.and_then(|arguments| arguments.get("all")).and_then(Value::as_bool) == Some(true);
            let folder = if all { None } else { call.working };
            let servers: Vec<Value> =
                dev_servers().list(folder).into_iter().filter(|server| call.sees(server)).map(with_urls).collect();
            Ok(json!({ "servers": servers }))
        }
        "dev_server_logs" => {
            let id = call.server_id(arguments)?;
            let limit = arguments
                .and_then(|arguments| arguments.get("maxBytes"))
                .and_then(Value::as_u64)
                .and_then(|limit| usize::try_from(limit).ok())
                .unwrap_or(DEFAULT_LOG_BYTES)
                .min(MAX_LOG_BYTES);
            let output = dev_servers().logs(&id, Some(limit)).unwrap_or_default();
            Ok(json!({ "server": dev_servers().info(&id).map(with_urls), "output": output }))
        }
        "dev_server_stop" => Ok(with_urls(dev_servers().stop(&call.server_id(arguments)?).await?)),
        "dev_server_restart" => {
            let id = call.server_id(arguments)?;
            let mut launch = dev_servers().launch_of(&id).ok_or("The dev server is gone.")?;
            let own = launch.agent_id.as_deref() == Some(call.sender);
            if call.limits.is_some() && !own {
                return Err(NOT_YOURS.into());
            }
            if own {
                launch.confinement = call.confinement();
            }
            call.approve(&launch).await?;
            dev_servers().confine(&id, launch.confinement);
            dev_servers().restart(&id).await?;
            let info = dev_servers().wait_for_port(&id, Duration::from_secs(DEFAULT_WAIT_SECONDS)).await;
            Ok(call.started(&id, info.unwrap_or(Value::Null)))
        }
        "project_scripts" => {
            let folder = call.folder(arguments)?;
            let mut scripts = project_scripts::read(&folder)?;
            if let Some(object) = scripts.as_object_mut() {
                object.insert("file".into(), json!(Path::new(&folder).join(project_scripts::FILE).display().to_string()));
            }
            Ok(scripts)
        }
        _ => Err(format!("Unknown tool {tool}.")),
    }
}
