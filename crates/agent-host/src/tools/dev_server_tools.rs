use super::env::Res;
use super::dispatch::Cx;
use crate::dev_servers::{Launch, dev_servers, normalize_page_path};
use crate::project_scripts;
use codebot_runtime::tools::{tool_failure, tool_result};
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

pub async fn handle(cx: &Cx<'_>, sender: &str, tool: &str, arguments: Option<&Value>) -> Res<Value> {
    let working = cx.env.agent_working_folder(sender)?;
    Ok(match run(sender, tool, arguments, working.as_deref()).await {
        Ok(answer) => tool_result(&answer),
        Err(message) => tool_failure(&message),
    })
}

fn server_id(arguments: Option<&Value>, working: Option<&str>) -> Result<String, String> {
    let wanted = argument(arguments, "id").ok_or("id is missing.")?;
    dev_servers()
        .find(wanted, working)
        .or_else(|| dev_servers().find(wanted, None))
        .ok_or_else(|| format!("There is no dev server {wanted}. Call codebot.dev_server_list for the ids."))
}

async fn run(sender: &str, tool: &str, arguments: Option<&Value>, working: Option<&str>) -> Result<Value, String> {
    match tool {
        "dev_server_start" => {
            let folder = folder_of(arguments, working)?;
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
            let launch = Launch { name, command, cwd: folder, agent_id: Some(sender.to_string()), script_id, path };
            let started = dev_servers().start(launch).await?;
            let id = started["id"].as_str().unwrap_or_default().to_string();
            let wait = arguments
                .and_then(|arguments| arguments.get("waitSeconds"))
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_WAIT_SECONDS)
                .min(MAX_WAIT_SECONDS);
            let info = dev_servers().wait_for_port(&id, Duration::from_secs(wait)).await.unwrap_or(started);
            let mut answer = with_urls(info);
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
            let folder = if all { None } else { working };
            let servers: Vec<Value> = dev_servers().list(folder).into_iter().map(with_urls).collect();
            Ok(json!({ "servers": servers }))
        }
        "dev_server_logs" => {
            let id = server_id(arguments, working)?;
            let limit = arguments
                .and_then(|arguments| arguments.get("maxBytes"))
                .and_then(Value::as_u64)
                .and_then(|limit| usize::try_from(limit).ok())
                .unwrap_or(DEFAULT_LOG_BYTES)
                .min(MAX_LOG_BYTES);
            let output = dev_servers().logs(&id, Some(limit)).unwrap_or_default();
            Ok(json!({ "server": dev_servers().info(&id).map(with_urls), "output": output }))
        }
        "dev_server_stop" => Ok(with_urls(dev_servers().stop(&server_id(arguments, working)?).await?)),
        "dev_server_restart" => {
            let id = server_id(arguments, working)?;
            dev_servers().restart(&id).await?;
            let info = dev_servers().wait_for_port(&id, Duration::from_secs(DEFAULT_WAIT_SECONDS)).await;
            Ok(with_urls(info.unwrap_or(Value::Null)))
        }
        "project_scripts" => {
            let folder = folder_of(arguments, working)?;
            let mut scripts = project_scripts::read(&folder)?;
            if let Some(object) = scripts.as_object_mut() {
                object.insert("file".into(), json!(Path::new(&folder).join(project_scripts::FILE).display().to_string()));
            }
            Ok(scripts)
        }
        _ => Err(format!("Unknown tool {tool}.")),
    }
}
