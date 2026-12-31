//! Replays the custom agent fixture that `src/main/rust-bridge/app-catalog-custom-agents.test.ts` records from the
//! TypeScript app: the same channel calls on a new folder with the same fake agents (shell scripts), cipher, agent
//! service and remote server answers must give the same results, errors with their references, agent service calls,
//! remote requests and store file. Paths in the folder are written as `<dir>` in the fixture.
#![cfg(unix)]
#[path = "../../bridge/tests/support/executable.rs"]
mod executable;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use codebot_app_catalog::custom_agents::{self, CustomAgents, CustomAgentsOptions, check, command};
use codebot_app_services::{AgentService, AppServices, Persist, RemoteRequestInit, RemoteServers, ServiceError};
use codebot_services::FakeCipher;
use serde_json::{Map, Value, json};

type Log = Arc<Mutex<Vec<String>>>;

/// The agent service of the recorder: it runs each write and logs the call.
struct Agents {
    log: Log,
}

#[async_trait]
impl AgentService for Agents {
    async fn custom_agent_usage(&self) -> Result<Vec<Value>, ServiceError> {
        self.log.lock().unwrap().push("customAgentUsage".to_owned());
        Ok(vec![json!({ "id": "my-agent", "text": "Used 3 of 10 today." })])
    }

    async fn reload_custom_agents(&self) -> Result<String, ServiceError> {
        self.log.lock().unwrap().push("reloadCustomAgents".to_owned());
        Ok("restarted".to_owned())
    }

    async fn save_custom_agent(&self, persist: Persist) -> Result<Value, ServiceError> {
        self.log.lock().unwrap().push("saveCustomAgent".to_owned());
        persist.await
    }

    async fn remove_custom_agent(&self, custom_agent_id: &str, persist: Persist) -> Result<Value, ServiceError> {
        self.log.lock().unwrap().push(format!("removeCustomAgent {custom_agent_id}"));
        persist.await
    }
}

/// The remote server of the recorder (`agents-server`): it has the custom agents and answers each route with a fixed
/// value; each request is logged as `<server> <path> <body>`.
struct Remote {
    log: Log,
}

#[async_trait]
impl RemoteServers for Remote {
    async fn supports_capability(&self, server_id: &str, _capability: &str) -> bool {
        server_id == "agents-server"
    }

    async fn request(&self, server_id: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
        let body = init.body.unwrap_or(Value::Null);
        self.log.lock().unwrap().push(format!("{server_id} {path} {body}"));
        Ok(match path {
            "/v1/admin/custom-agents/list" => json!([{
                "id": "remote-agent", "name": "Remote", "command": "/opt/agent", "args": [], "envNames": ["TOKEN"],
                "usagePrompt": null, "resolvedCommand": "/opt/agent",
            }]),
            "/v1/admin/custom-agents/save" => json!({ "agents": [], "restart": "restarted" }),
            "/v1/admin/custom-agents/delete" => json!({ "agents": [], "restart": "later" }),
            _ => Value::Null,
        })
    }
}

/// JavaScript has one number type: an integral float is the same value as the integer.
fn normalize(value: &Value) -> Value {
    match value {
        Value::Number(number) => match number.as_f64() {
            Some(float) if number.is_f64() && float.fract() == 0.0 && float.abs() < 9_007_199_254_740_992.0 => {
                json!(float as i64)
            }
            _ => value.clone(),
        },
        Value::Array(items) => Value::Array(items.iter().map(normalize).collect()),
        Value::Object(fields) => {
            Value::Object(fields.iter().map(|(key, field)| (key.clone(), normalize(field))).collect::<Map<_, _>>())
        }
        _ => value.clone(),
    }
}

/// `<dir>` as the folder.
fn in_folder(value: &Value, folder: &str) -> Value {
    serde_json::from_str(&value.to_string().replace("<dir>", folder)).unwrap()
}

/// The folder as `<dir>`.
fn as_fixture(value: &Value, folder: &str) -> Value {
    serde_json::from_str(&value.to_string().replace(folder, "<dir>")).unwrap()
}

/// A direct `checkAcpAgent(target)` call.
async fn direct_check(target: &Value) -> Result<Value, codebot_app_catalog::error::ChannelError> {
    let env = target["env"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned()))
        .collect();
    check::check_acp_agent(check::CheckTarget {
        executable: target["executable"].as_str().unwrap().to_owned(),
        args: target["args"].as_array().unwrap().iter().map(|arg| arg.as_str().unwrap().to_owned()).collect(),
        env,
        path: target["path"].as_str().map(str::to_owned),
        timeout: target["timeoutMs"].as_u64().map_or(check::CHECK_TIMEOUT, Duration::from_millis),
        list_models: target["listModels"].as_bool().unwrap_or(false),
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_custom_agent_channels_answer_as_the_recorded_typescript_app() {
    let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/custom-agents.json");
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(fixture_path).unwrap()).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let folder_path = temp.path().canonicalize().unwrap();
    let folder = folder_path.display().to_string();
    for (name, text) in fixture["agents"].as_object().unwrap() {
        let file = folder_path.join(name);
        executable::write(&file, text.as_str().unwrap());
    }
    let (service_log, remote_log): (Log, Log) = Default::default();
    let services = AppServices::not_ready();
    services.install_agents(Arc::new(Agents { log: Arc::clone(&service_log) }));
    services.install_servers(Arc::new(Remote { log: Arc::clone(&remote_log) }));
    let search = vec![folder.clone()];
    let launch_path = fixture["launchPath"].as_str().unwrap().to_owned();
    let agents = CustomAgents::new(CustomAgentsOptions {
        path: folder_path.join("custom-agents.json"),
        cipher: Box::new(FakeCipher { persist: true }),
        services,
        resolve: Arc::new(move |name| command::resolve_agent_command_in(name, Some(&search)).ok().flatten()),
        launch_path: Arc::new(move || Some(launch_path.clone())),
        check_timeout: check::CHECK_TIMEOUT,
    });
    for (index, step) in fixture["steps"].as_array().unwrap().iter().enumerate() {
        let method = step["method"].as_str().unwrap();
        let params = in_folder(&step["params"], &folder);
        let outcome = if method == "check" {
            direct_check(&params).await
        } else {
            custom_agents::call(&agents, method, params).await
        };
        let outcome = match outcome {
            Ok(result) => json!({ "result": as_fixture(&result, &folder) }),
            Err(error) => {
                json!({ "error": { "message": error.message.replace(&folder, "<dir>"), "reference": error.reference } })
            }
        };
        assert_eq!(
            normalize(&outcome),
            normalize(&step["outcome"]),
            "step {index} ({method} {}): the outcome differs",
            step["params"]
        );
    }
    let service: Vec<Value> = service_log.lock().unwrap().iter().cloned().map(Value::String).collect();
    assert_eq!(Value::Array(service), fixture["service"], "the agent service calls differ");
    let remote: Vec<Value> = remote_log.lock().unwrap().iter().cloned().map(Value::String).collect();
    assert_eq!(Value::Array(remote), fixture["remote"], "the remote requests differ");
    let file = std::fs::read_to_string(folder_path.join("custom-agents.json"))
        .map_or(Value::Null, |text| Value::String(text.replace(&folder, "<dir>")));
    assert_eq!(file, fixture["file"], "the store file differs");
}
