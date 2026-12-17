//! Replays `tests/fixtures/folder-groups.json`, recorded from the Electron app by
//! `tools/record-folder-groups.test.ts` (the real `agent-folder-handlers.ts` and `channel-folder-handlers.ts` on the
//! real services, called through `ipcMain`), against `codebot_workspace_app` on the same folder tree: every answer,
//! every error (text and user-error reference) and every effect in order (agent updates, channel saves, capability
//! checks, remote requests, folder dialogs). Also the service's `browse` and the remote answer checks.
//!
//! Unix only: the recording has POSIX paths (`/`, `path.join` with `/`).
#![cfg(unix)]

use async_trait::async_trait;
use codebot_app_services::{
    AgentService, AppServices, Decoder, RemoteRequestInit, RemoteServers, ServiceError, ShellEffects,
};
use codebot_workspace_app::agent_folders::{self, AgentFolders, AgentFoldersConfig};
use codebot_workspace_app::channel_folders::{self, ChannelFolders, ChannelFoldersConfig};
use codebot_workspace_app::ports::{FolderPicker, ProjectContexts};
use codebot_workspace_app::remote;
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

type Log = Arc<Mutex<Vec<Value>>>;

struct Agents {
    agents: Mutex<Vec<Value>>,
    channels: Mutex<Vec<Value>>,
    shared: PathBuf,
    log: Log,
}

#[async_trait]
impl AgentService for Agents {
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.agents.lock().unwrap().clone())
    }

    async fn update_agent(&self, input: Value, _initiating: Option<&str>, _queue: bool) -> Result<Value, ServiceError> {
        self.log.lock().unwrap().push(json!({ "updateAgent": input }));
        let mut agents = self.agents.lock().unwrap();
        let id = input["agentId"].as_str().unwrap_or_default().to_owned();
        let agent = agents
            .iter_mut()
            .find(|agent| agent["id"] == id.as_str())
            .ok_or_else(|| ServiceError::new("Unknown agent."))?;
        // `{ ...agent, ...fields }`: a known key keeps its place, a new one goes last.
        for (key, value) in input.as_object().into_iter().flatten().filter(|(key, _)| *key != "agentId") {
            agent[key.as_str()] = value.clone();
        }
        Ok(agent.clone())
    }

    async fn shared_root(&self) -> Result<PathBuf, ServiceError> {
        Ok(self.shared.clone())
    }

    async fn get_channel(&self, channel_id: &str) -> Result<Value, ServiceError> {
        let channels = self.channels.lock().unwrap();
        channels
            .iter()
            .find(|channel| channel["id"] == channel_id)
            .cloned()
            .ok_or_else(|| ServiceError::new("Channel not found."))
    }

    async fn set_channel_folders(&self, channel_id: &str, folders: Vec<String>) -> Result<Value, ServiceError> {
        self.log.lock().unwrap().push(json!({ "setFolders": { "channelId": channel_id, "folders": folders } }));
        let mut channels = self.channels.lock().unwrap();
        let channel = channels
            .iter_mut()
            .find(|channel| channel["id"] == channel_id)
            .ok_or_else(|| ServiceError::new("Channel not found."))?;
        let fields = channel.as_object_mut().unwrap();
        if folders.is_empty() {
            fields.shift_remove("folders");
        } else {
            fields.insert("folders".into(), json!(folders));
        }
        Ok(channel.clone())
    }
}

struct Servers {
    answers: Value,
    log: Log,
}

#[async_trait]
impl RemoteServers for Servers {
    async fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
        self.log.lock().unwrap().push(json!({ "capability": { "serverId": server_id, "capability": capability } }));
        server_id == "s1"
    }

    async fn request(&self, server_id: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
        let mut sent = Map::new();
        if let Some(method) = init.method {
            sent.insert("method".into(), Value::from(method));
        }
        if let Some(body) = init.body {
            sent.insert("body".into(), body);
        }
        self.log.lock().unwrap().push(json!({ "request": { "serverId": server_id, "path": path, "init": sent } }));
        Ok(self.answers[path].clone())
    }
}

#[derive(Default)]
struct Shell {
    log: Log,
    answers: Mutex<VecDeque<Value>>,
    held: Mutex<Option<oneshot::Sender<Value>>>,
}

#[async_trait]
impl ShellEffects for Shell {
    async fn show_open_dialog(&self, options: Value) -> Result<Value, ServiceError> {
        self.log.lock().unwrap().push(json!({ "dialog": options }));
        let answer = self.answers.lock().unwrap().pop_front().expect("a scripted dialog answer");
        if answer == "hold" {
            let (release, held) = oneshot::channel();
            *self.held.lock().unwrap() = Some(release);
            return Ok(held.await.expect("released"));
        }
        Ok(answer)
    }
}

struct World {
    _dir: tempfile::TempDir,
    fixture: Value,
    log: Log,
    shell: Arc<Shell>,
    agents: Arc<AgentFolders>,
    channels: Arc<ChannelFolders>,
}

fn build_tree(root: &Path, tree: &Value) {
    let list = |key: &str| tree[key].as_array().unwrap().clone();
    for dir in list("dirs") {
        std::fs::create_dir_all(root.join(dir.as_str().unwrap())).unwrap();
    }
    for file in list("files") {
        std::fs::write(root.join(file.as_str().unwrap()), "x").unwrap();
    }
    for link in list("links") {
        let (link, target) = (link[0].as_str().unwrap(), link[1].as_str().unwrap());
        std::os::unix::fs::symlink(root.join(target), root.join(link)).unwrap();
    }
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let text =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/folder-groups.json")).unwrap();
    let parent = root.parent().unwrap().to_str().unwrap();
    let fixture: Value =
        serde_json::from_str(&text.replace("<root>", root.to_str().unwrap()).replace("<parent>", parent)).unwrap();
    build_tree(&root, &fixture["tree"]);
    let log: Log = Arc::default();
    let shell = Arc::new(Shell { log: Arc::clone(&log), ..Shell::default() });
    let services = AppServices::not_ready();
    services.install_agents(Arc::new(Agents {
        agents: Mutex::new(fixture["agents"].as_array().unwrap().clone()),
        channels: Mutex::new(fixture["channels"].as_array().unwrap().clone()),
        shared: PathBuf::from(fixture["sharedRoot"].as_str().unwrap()),
        log: Arc::clone(&log),
    }));
    services.install_servers(Arc::new(Servers { answers: fixture["remoteAnswers"].clone(), log: Arc::clone(&log) }));
    services.install_shell(Arc::clone(&shell) as Arc<dyn ShellEffects>);
    let projects = Arc::new(ProjectContexts::default());
    let known = fixture["projects"].clone();
    projects.set(Arc::new(move |agent_id| known.get(agent_id).cloned()));
    let members = fixture["memberFolders"].clone();
    // The app's groups share one folder picker (one dialog at a time).
    let picker = Arc::new(FolderPicker::default());
    let user_data = fixture["userData"].as_str().unwrap().to_owned();
    let mut config = AgentFoldersConfig::new(services.clone(), user_data.clone());
    config.home = Some(fixture["home"].as_str().unwrap().to_owned());
    config.member_folders = Arc::new(move |agent_id| {
        Ok(members
            .get(agent_id)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect())
    });
    config.projects = projects;
    config.picker = Arc::clone(&picker);
    config.volumes = Arc::new(|_| Vec::new());
    let agents = AgentFolders::new(config);
    let channels = ChannelFolders::new(ChannelFoldersConfig { services, user_data, picker });
    World { _dir: dir, fixture, log, shell, agents, channels }
}

impl World {
    async fn call(&self, channel: &str, params: &Value) -> Result<Value, ServiceError> {
        if channel_folders::METHODS.contains(&channel) {
            self.channels.call(channel, params).await
        } else {
            assert!(agent_folders::METHODS.contains(&channel), "{channel}");
            self.agents.call(channel, params).await
        }
    }

    fn script(&self, step: &Value) {
        self.log.lock().unwrap().clear();
        let answers = step.get("dialog").and_then(Value::as_array).cloned().unwrap_or_default();
        *self.shell.answers.lock().unwrap() = answers.into();
    }

    fn effects(&self) -> Value {
        assert!(self.shell.answers.lock().unwrap().is_empty(), "every scripted dialog answer is used");
        Value::Array(self.log.lock().unwrap().clone())
    }
}

/// The recorded result of a call: `{ answer }`, or `{ error: { name, message } }` as Electron's `carryReference`
/// leaves it (`Error`, or `Error[ref:<reference>]` for an error with a user-error reference).
fn expected(recorded: &Value) -> Result<Value, ServiceError> {
    if let Some(answer) = recorded.get("answer") {
        return Ok(answer.clone());
    }
    let error = &recorded["error"];
    let name = error["name"].as_str().unwrap();
    let message = error["message"].as_str().unwrap().to_owned();
    match name.strip_prefix("Error[ref:").and_then(|rest| rest.strip_suffix(']')) {
        Some(reference) => Err(ServiceError::with_reference(message, reference)),
        None => {
            assert_eq!(name, "Error", "a runtime error was recorded: {error}");
            Err(ServiceError::new(message))
        }
    }
}

fn check(index: usize, step: &Value, actual: &Result<Value, ServiceError>, recorded: &Value) {
    let wanted = expected(recorded);
    assert!(
        *actual == wanted,
        "step {index}: {} {}\n wanted: {wanted:?}\n    got: {actual:?}",
        step["channel"],
        step["params"]
    );
}

async fn replay(world: &World, steps: &[Value]) {
    for (index, step) in steps.iter().enumerate() {
        if let Some(overlap) = step.get("overlap") {
            let (first, second) = (&overlap["first"], &overlap["second"]);
            world.log.lock().unwrap().clear();
            *world.shell.answers.lock().unwrap() = VecDeque::from([json!("hold")]);
            let pending = {
                let (agents, channels) = (Arc::clone(&world.agents), Arc::clone(&world.channels));
                let (channel, params) = (first["channel"].as_str().unwrap().to_owned(), first["params"].clone());
                tokio::spawn(async move {
                    if channel_folders::METHODS.contains(&channel.as_str()) {
                        channels.call(&channel, &params).await
                    } else {
                        agents.call(&channel, &params).await
                    }
                })
            };
            while world.shell.held.lock().unwrap().is_none() {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            let during = world.call(second["channel"].as_str().unwrap(), &second["params"]).await;
            check(index, second, &during, &overlap["secondResult"]);
            let release = world.shell.held.lock().unwrap().take().unwrap();
            release.send(overlap["answer"].clone()).unwrap();
            let result = pending.await.unwrap();
            check(index, first, &result, &overlap["firstResult"]);
            assert_eq!(world.effects(), step["effects"], "step {index}: the effects of the overlapping dialogs");
            continue;
        }
        world.script(step);
        let actual = world.call(step["channel"].as_str().unwrap(), &step["params"]).await;
        check(index, step, &actual, step);
        assert_eq!(
            world.effects(),
            step["effects"],
            "step {index}: the effects of {} {}",
            step["channel"],
            step["params"]
        );
    }
}

/// The recorder ran the agent steps, then the channel steps, on one app: the channel steps see the agents as the
/// agent steps left them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_folder_and_channel_folder_channels_answer_as_electron() {
    let world = world();
    let agent_steps = world.fixture["agentSteps"].as_array().unwrap().clone();
    let channel_steps = world.fixture["channelSteps"].as_array().unwrap().clone();
    assert!(agent_steps.len() > 150 && channel_steps.len() > 40);
    replay(&world, &agent_steps).await;
    replay(&world, &channel_steps).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_folder_browser_of_other_computers_lists_as_electron() {
    let world = world();
    for case in world.fixture["browse"].as_array().unwrap() {
        let path = case["path"].as_str();
        let mut answer = world.agents.browse(path).await;
        if let Some(fields) = answer.as_mut().and_then(Value::as_object_mut) {
            assert_eq!(fields.shift_remove("volumes"), Some(json!([])));
        }
        assert_eq!(answer.unwrap_or(Value::Null), case["answer"], "browse {path:?}");
    }
}

#[test]
fn the_remote_answers_are_checked_as_electron() {
    let text =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/folder-groups.json")).unwrap();
    let fixture: Value = serde_json::from_str(&text).unwrap();
    let samples = fixture["decoders"].as_array().unwrap();
    assert!(samples.len() > 100);
    for sample in samples {
        let decode: Decoder = match sample["decoder"].as_str().unwrap() {
            "agentFolderList" => remote::decode_agent_folder_list,
            "agentFolderChange" => remote::decode_agent_folder_change,
            "agentExclusionChange" => remote::decode_agent_exclusion_change,
            "agentFolderBrowse" => remote::decode_agent_folder_browse,
            "channelFolderList" => remote::decode_channel_folder_list,
            "channelFolderChange" => remote::decode_channel_folder_change,
            other => panic!("unknown decoder {other}"),
        };
        let value = &sample["value"];
        let wanted =
            if sample["ok"] == true { Ok(value.clone()) } else { Err(sample["error"].as_str().unwrap().to_owned()) };
        assert_eq!(decode(value), wanted, "{} {value}", sample["decoder"]);
    }
}

/// W-17: what the registered channels check before the service sees a renderer call (the replays above call the
/// services themselves).
#[tokio::test]
async fn a_renderer_path_is_refused_unless_the_main_side_handed_it_out() {
    use codebot_app_services::path_grants::approve;
    let w = world();
    let agent = w.fixture["agents"][0].clone();
    let (id, workspace) = (agent["id"].as_str().unwrap(), agent["workspacePath"].as_str().unwrap());
    let elsewhere = tempfile::tempdir().unwrap();
    let raw = |path: &str| json!({ "serverId": "local", "payload": { "agentId": id, "path": path } });
    let refused = |result: Result<(), ServiceError>| result.unwrap_err().message;
    // Agent folders: a raw path outside what the agent reaches is refused; one inside its workspace passes.
    let outside = elsewhere.path().to_str().unwrap();
    assert_eq!(refused(w.agents.gate(agent_folders::ADD, &raw(outside)).await), "File not granted. Drop or choose the file again.");
    assert!(w.agents.gate(agent_folders::ADD, &raw(&format!("{workspace}/sub"))).await.is_ok());
    // A dropped folder (approved by the shell once) passes, once.
    approve(elsewhere.path());
    assert!(w.agents.gate(agent_folders::ADD, &raw(outside)).await.is_ok());
    assert!(w.agents.gate(agent_folders::ADD, &raw(outside)).await.is_err());
    // Another server's path is that host's own.
    assert!(w.agents.gate(agent_folders::ADD, &json!({ "serverId": "s1", "payload": { "agentId": id, "path": outside } })).await.is_ok());
    // Channel folders: a raw path is refused, an approved one passes once.
    let channel = json!({ "serverId": "local", "payload": { "channelId": "c1", "path": outside } });
    assert!(w.channels.gate(channel_folders::ADD, &channel).is_err());
    approve(elsewhere.path());
    assert!(w.channels.gate(channel_folders::ADD, &channel).is_ok());
    assert!(w.channels.gate(channel_folders::ADD, &channel).is_err());
}

/// `agent-folder-create-v1`: the host makes the folder and answers with its listing; the app sends the request only to
/// a server, and only with the capability.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_is_made_on_the_host_and_asked_for_on_another_server() {
    let w = world();
    let elsewhere = tempfile::tempdir().unwrap();
    let parent = std::fs::canonicalize(elsewhere.path()).unwrap().to_str().unwrap().to_owned();
    let listing = w.agents.create_folder(&parent, "Plans").await.unwrap();
    assert_eq!((&listing["path"], &listing["parentPath"]), (&json!(format!("{parent}/Plans")), &json!(parent)));
    let taken = w.agents.create_folder(&parent, "Plans").await.unwrap_err();
    assert_eq!(taken.reference.as_deref(), Some(agent_folders::FOLDER_NAME_TAKEN_CODE));
    let shared = w.fixture["sharedRoot"].as_str().unwrap().to_owned();
    for (path, name) in [(parent.as_str(), ".."), (shared.as_str(), "new"), (w.fixture["userData"].as_str().unwrap(), "new")] {
        let refused = w.agents.create_folder(path, name).await.unwrap_err();
        assert_eq!(refused.reference.as_deref(), Some(agent_folders::FOLDER_REFUSED_CODE), "{path} {name}");
    }

    w.log.lock().unwrap().clear();
    let body = json!({ "agentId": "a1", "path": "/home", "name": "Plans" });
    let input = |server: &str| json!({ "serverId": server, "payload": body });
    assert!(w.agents.call(agent_folders::CREATE, &input("local")).await.is_err());
    assert_eq!(w.effects(), json!([]));
    assert!(w.agents.call(agent_folders::CREATE, &input("old")).await.is_err(), "a server without the capability");
    let asked = |server: &str| json!({ "capability": { "serverId": server, "capability": remote::AGENT_FOLDER_CREATE_CAPABILITY } });
    assert_eq!(w.effects(), json!([asked("old")]));
    let _ = w.agents.call(agent_folders::CREATE, &input("s1")).await;
    let sent = json!({ "request": { "serverId": "s1", "path": remote::AGENT_FOLDER_CREATE, "init": { "method": "POST", "body": body } } });
    assert_eq!(w.effects(), json!([asked("old"), asked("s1"), sent]));
}
