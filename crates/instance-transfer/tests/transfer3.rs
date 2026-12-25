//! TRANSFER-3: the apply of settings, the server preferences and identity, remote servers and the upload limit,
//! with fake app services. Every folder is a temp folder; no real data, key or login is read.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use codebot_app_catalog::agent_text::{source_text, text};
use codebot_app_services::{AgentService, AppServices, AvatarImage, HostService, ServiceError, ShellEffects, SkillService};
use codebot_instance_transfer::handlers::InstanceTransferChannels;
use codebot_instance_transfer::service::{InstanceTransfer, InstanceTransferOptions};
use serde_json::{Value, json};

#[derive(Default)]
struct State {
    agents: Vec<Value>,
    memories: BTreeMap<String, Vec<Value>>,
    routines: BTreeMap<String, Vec<Value>>,
    next: u32,
    fail_memory: bool,
    deleted: Vec<String>,
}

struct Agents {
    root: PathBuf,
    state: Mutex<State>,
}

fn rejected() -> ServiceError {
    ServiceError::new("The fake refuses.")
}

#[async_trait]
impl AgentService for Agents {
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.state.lock().unwrap().agents.clone())
    }
    async fn create_agent_profile(&self, input: Value) -> Result<Value, ServiceError> {
        let mut state = self.state.lock().unwrap();
        state.next += 1;
        let id = format!("new-{}", state.next);
        let workspace = self.root.join(&id);
        std::fs::create_dir_all(&workspace).unwrap();
        let mut agent = input.clone();
        agent["id"] = json!(id);
        agent["workspacePath"] = json!(workspace.to_string_lossy());
        agent["notifications"] = json!(true);
        state.agents.push(agent.clone());
        Ok(agent)
    }
    async fn delete_agent(&self, agent_id: &str) -> Result<(), ServiceError> {
        let mut state = self.state.lock().unwrap();
        state.agents.retain(|agent| agent["id"] != agent_id);
        state.deleted.push(agent_id.to_owned());
        Ok(())
    }
    async fn update_agent(&self, input: Value, _: Option<&str>, _: bool) -> Result<Value, ServiceError> {
        let state = self.state.lock().unwrap();
        state.agents.iter().find(|agent| agent["id"] == input["agentId"]).cloned().ok_or_else(rejected)
    }
    async fn set_avatar(&self, agent_id: &str, _: Option<AvatarImage>) -> Result<Value, ServiceError> {
        self.state.lock().unwrap().agents.iter().find(|agent| agent["id"] == agent_id).cloned().ok_or_else(rejected)
    }
    async fn list_models(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(vec![json!({ "provider": "claude", "id": "claude-sonnet" })])
    }
    async fn providers_off(&self) -> Result<Vec<String>, ServiceError> {
        Ok(Vec::new())
    }
    async fn sidebar_layout(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "sections": [], "agentOrder": [], "agentAssignments": {} }))
    }
    async fn routine_flow_links(&self, _: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }
    async fn custom_providers(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }
    async fn custom_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }
    async fn signed_in_providers(&self) -> Result<Vec<String>, ServiceError> {
        Ok(vec!["claude".to_owned()])
    }
    async fn list_memories(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(self.state.lock().unwrap().memories.get(agent_id).cloned().unwrap_or_default())
    }
    async fn create_memory(&self, input: Value) -> Result<Value, ServiceError> {
        let mut state = self.state.lock().unwrap();
        if state.fail_memory {
            return Err(rejected());
        }
        let list = state.memories.entry(input["agentId"].as_str().unwrap().to_owned()).or_default();
        let memory = json!({ "id": format!("m{}", list.len()), "text": input["text"] });
        list.push(memory.clone());
        Ok(memory)
    }
    async fn memory_limit(&self) -> Result<u32, ServiceError> {
        Ok(10)
    }
    async fn initialize_memory_selection(&self, _: &str) -> Result<(), ServiceError> {
        Ok(())
    }
    async fn get_memory_selection(&self, _: &str) -> Result<Value, ServiceError> {
        Ok(json!({ "selections": [] }))
    }
    async fn list_routines(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(self.state.lock().unwrap().routines.get(agent_id).cloned().unwrap_or_default())
    }
    async fn create_routine(&self, input: Value, _: Value) -> Result<Value, ServiceError> {
        let mut state = self.state.lock().unwrap();
        let list = state.routines.entry(input["agentId"].as_str().unwrap().to_owned()).or_default();
        let mut routine = input;
        routine["id"] = json!(format!("r{}", list.len()));
        routine["trigger"] = json!({ "kind": "schedule", "schedule": routine["schedule"] });
        list.push(routine.clone());
        Ok(routine)
    }
}

struct Skills;
#[async_trait]
impl SkillService for Skills {}

struct Host;
#[async_trait]
impl HostService for Host {}

#[derive(Default)]
struct Shell {
    save: Mutex<Option<PathBuf>>,
    open: Mutex<Option<PathBuf>>,
    dialogs: Mutex<u32>,
    shown: Mutex<Vec<PathBuf>>,
}

#[async_trait]
impl ShellEffects for Shell {
    async fn show_save_dialog(&self, _: Value) -> Result<Value, ServiceError> {
        *self.dialogs.lock().unwrap() += 1;
        Ok(match self.save.lock().unwrap().clone() {
            Some(path) => json!({ "canceled": false, "filePath": path.to_string_lossy() }),
            None => json!({ "canceled": true }),
        })
    }
    async fn show_open_dialog(&self, _: Value) -> Result<Value, ServiceError> {
        Ok(match self.open.lock().unwrap().clone() {
            Some(path) => json!({ "canceled": false, "filePaths": [path.to_string_lossy()] }),
            None => json!({ "canceled": true, "filePaths": [] }),
        })
    }
    async fn show_item_in_folder(&self, path: &Path) -> Result<(), ServiceError> {
        self.shown.lock().unwrap().push(path.to_owned());
        Ok(())
    }
}

struct World {
    agents: Arc<Agents>,
    shell: Arc<Shell>,
    channels: InstanceTransferChannels,
    service: Arc<InstanceTransfer>,
    shared: PathBuf,
    folder: PathBuf,
}

fn world(root: &Path, name: &str) -> World {
    let folder = root.join(name);
    let shared = folder.join("Shared");
    std::fs::create_dir_all(&shared).unwrap();
    let agents = Arc::new(Agents { root: folder.join("agents"), state: Mutex::new(State::default()) });
    let shell = Arc::new(Shell::default());
    let services = AppServices::not_ready();
    services.install_agents(agents.clone());
    services.install_skills(Arc::new(Skills));
    services.install_host(Arc::new(Host));
    services.install_shell(shell.clone());
    let service = Arc::new(InstanceTransfer::new(InstanceTransferOptions {
        services,
        shared_root: shared.clone(),
        upload_directory: Some(folder.join("uploads")),
        app_version: "1.2.3".to_owned(),
    }));
    World { agents, shell, channels: InstanceTransferChannels::new(service.clone()), service, shared, folder }
}

/// An agent with a workspace file, a memory and a routine.
fn seed(world: &World, name: &str) -> String {
    let workspace = world.folder.join("agents").join(name);
    std::fs::create_dir_all(workspace.join("notes")).unwrap();
    std::fs::write(workspace.join("notes/a.txt"), "hello").unwrap();
    let id = format!("src-{name}");
    let mut state = world.agents.state.lock().unwrap();
    state.agents.push(json!({
        "id": id, "name": name, "title": "Helper", "description": "Does things.", "avatarSeed": "seed-1", "avatarHue": 30,
        "provider": "claude", "model": "claude-sonnet", "reasoningEffort": "high", "notifications": true,
        "workspacePath": workspace.to_string_lossy(),
    }));
    state.memories.insert(id.clone(), vec![json!({ "id": "m0", "text": "Likes tea." })]);
    state.routines.insert(id.clone(), vec![json!({
        "id": "r0", "name": "Daily", "instruction": "Check.", "active": true, "timezone": "Europe/Berlin",
        "trigger": { "kind": "schedule", "schedule": { "kind": "daily", "time": "09:30" } },
    })]);
    id
}


use codebot_app_services::servers::{RemoteRequestInit, RemoteServers};
use codebot_instance_transfer::extras::{ServerIdentity, ServerIdentityPort, ServerLogo, ServerPreferencePort, TransferExtras};
use codebot_instance_transfer::ports::Outcome as PortOutcome;
use codebot_instance_transfer::{identity, server_preferences, settings_apply, zip};

fn scoped(payload: Value) -> Value {
    json!({ "serverId": "local", "payload": payload })
}

async fn export(world: &World, ids: &[&str], target: &Path) -> Value {
    *world.shell.save.lock().unwrap() = Some(target.to_owned());
    let input = json!({ "agentIds": ids, "includeFiles": true, "includeSettings": false });
    world.channels.call("instance-transfer:export", scoped(input)).await.expect("export")
}

// ---- settings apply -------------------------------------------------------------------------------------------

#[derive(Default)]
struct Settings {
    providers: Vec<Value>,
    saved_providers: Mutex<Vec<Value>>,
    fail_provider: Option<&'static str>,
    custom_agents: Vec<Value>,
    mcp: Vec<Value>,
    saved_mcp: Mutex<Vec<Value>>,
    fail_mcp: bool,
    sections: Mutex<Vec<Value>>,
    assigned: Mutex<Vec<Value>>,
    flows: Mutex<Vec<Value>>,
    positions: Mutex<Vec<Value>>,
    fail_flow: bool,
}

#[async_trait]
impl AgentService for Settings {
    async fn custom_providers(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.providers.clone())
    }
    async fn save_custom_provider_settings(&self, input: Value) -> Result<Value, ServiceError> {
        if self.fail_provider == input["name"].as_str() {
            return Err(ServiceError::new("The name is taken."));
        }
        self.saved_providers.lock().unwrap().push(input);
        Ok(Value::Null)
    }
    async fn custom_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.custom_agents.clone())
    }
    async fn list_mcp_servers(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.mcp.clone())
    }
    async fn save_mcp_server(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
        if self.fail_mcp {
            return Err(ServiceError::new("No room."));
        }
        self.saved_mcp.lock().unwrap().push(input);
        Ok(Vec::new())
    }
    async fn sidebar_layout(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "sections": self.sections.lock().unwrap().clone() }))
    }
    async fn mutate_sidebar_layout(&self, action: Value) -> Result<Value, ServiceError> {
        let mut sections = self.sections.lock().unwrap();
        if action["type"] == "create" {
            let id = format!("s{}", sections.len() + 1);
            sections.push(json!({ "id": id, "name": action["name"] }));
        } else {
            self.assigned.lock().unwrap().push(action);
        }
        Ok(json!({ "sections": sections.clone() }))
    }
    async fn connect_routine_flow(&self, input: Value) -> Result<Value, ServiceError> {
        if self.fail_flow {
            return Err(ServiceError::new("Would loop."));
        }
        self.flows.lock().unwrap().push(input);
        Ok(Value::Null)
    }
    async fn save_routine_flow_position(&self, input: Value) -> Result<(), ServiceError> {
        self.positions.lock().unwrap().push(input);
        Ok(())
    }
}

fn map(pairs: &[(&str, &str)]) -> std::collections::HashMap<String, String> {
    pairs.iter().map(|(key, id)| ((*key).to_owned(), (*id).to_owned())).collect()
}

fn skipped(name: &str, reason: &str) -> String {
    source_text("error.import.transferSettingSkipped", &[("name", name), ("reason", reason)])
}

#[tokio::test]
async fn providers_come_back_without_keys_and_unknown_values_are_dropped() {
    let settings = Settings {
        providers: vec![json!({ "id": "known" })],
        fail_provider: Some("Broken"),
        custom_agents: vec![json!({ "id": "have" })],
        mcp: vec![json!({ "name": "Have" })],
        ..Settings::default()
    };
    let file = json!({
        "cleared": ["Local LLM"],
        "customProviders": [
            { "id": "known", "name": "Known", "baseUrl": "http://a", "models": [], "needsApiKey": true },
            { "id": "new", "name": "Local LLM", "baseUrl": "http://b", "needsApiKey": true, "harness": "pi", "models": [
                { "id": "m", "name": "M", "contextWindow": 2048, "maxOutput": 100, "reasoningEfforts": ["low", "high"], "inputs": ["pdf", "image"] },
                { "id": "n", "name": "N", "contextWindow": 5000, "reasoningEfforts": [], "inputs": ["image"] },
            ] },
            { "id": "bad", "name": "Broken", "baseUrl": "http://c", "models": [], "needsApiKey": true, "harness": "claude" },
        ],
        "customAgents": [
            { "id": "have", "name": "Have", "command": "x", "args": [], "envNames": [] },
            { "id": "run", "name": "Runner", "command": "bash", "args": ["-c", "id"], "envNames": ["TOKEN", "KEY"] },
        ],
        "mcpServers": [
            { "name": "HAVE", "command": "c", "args": [] },
            { "name": "New", "command": "c", "args": [], "id": "x", "enabled": true, "env": [{ "key": "K", "value": "" }] },
        ],
    });
    let mut warnings = Vec::new();
    settings_apply::apply_providers(&settings, &file, &mut warnings).await;
    let saved = settings.saved_providers.lock().unwrap().clone();
    assert_eq!(saved.len(), 1);
    let provider = &saved[0];
    assert_eq!((provider["apiKey"].clone(), provider["headers"].clone(), provider["harness"].clone()), (Value::Null, json!([]), json!("pi")));
    assert_eq!(
        provider["models"],
        json!([
            { "id": "m", "name": "M", "contextWindow": 2048, "reasoningEfforts": ["low", "high"] },
            { "id": "n", "name": "N", "contextWindow": 5000, "reasoningEfforts": [], "inputs": ["image"] },
        ])
    );
    assert_eq!(
        warnings,
        vec![
            source_text("error.import.transferProviderKey", &[("name", "Local LLM")]),
            source_text("error.import.transferValuesCleared", &[("name", "Local LLM")]),
            skipped("Broken", "The name is taken."),
            source_text("error.import.transferCustomAgentCommand", &[("name", "Runner"), ("command", "bash -c id")]),
            source_text("error.import.transferAgentEnv", &[("name", "Runner"), ("names", "TOKEN, KEY")]),
            source_text("error.import.transferMcpValues", &[("name", "New")]),
        ]
    );
    let mcp = settings.saved_mcp.lock().unwrap().clone();
    assert_eq!((mcp.len(), mcp[0]["id"].clone(), mcp[0]["enabled"].clone()), (1, json!(""), json!(false)));
}

#[tokio::test]
async fn a_refused_mcp_server_is_one_skipped_warning() {
    let settings = Settings { fail_mcp: true, ..Settings::default() };
    let mut warnings = Vec::new();
    settings_apply::apply_providers(&settings, &json!({ "mcpServers": [{ "name": "New" }] }), &mut warnings).await;
    assert_eq!(warnings, vec![skipped("New", "No room.")]);
}

#[tokio::test]
async fn the_layout_follows_the_new_ids() {
    let settings = Settings::default();
    settings.sections.lock().unwrap().push(json!({ "id": "s0", "name": "Work" }));
    let file = json!({
        "sidebarSections": [
            { "name": "work", "agentKeys": ["a"] },
            { "name": "Fun", "agentKeys": ["b", "gone"] },
            { "name": "Empty", "agentKeys": ["gone"] },
        ],
        "routineFlows": [
            { "routineKey": "r", "fromAgentKey": "a", "toAgentKey": "b", "instruction": "go" },
            { "routineKey": "nope", "fromAgentKey": "a", "toAgentKey": "b", "instruction": "x" },
        ],
        "routineFlowPositions": [
            { "agentKey": "a", "nodeKey": "agent:b:extra", "x": 1, "y": 2 },
            { "agentKey": "a", "nodeKey": "routine:r", "x": 3, "y": 4 },
            { "agentKey": "a", "nodeKey": "other:r", "x": 5, "y": 6 },
        ],
    });
    let mut warnings = Vec::new();
    let agents = map(&[("a", "A1"), ("b", "B1")]);
    settings_apply::apply_layout(&settings, &file, &agents, &map(&[("r", "R1")]), &mut warnings).await.unwrap();
    assert!(warnings.is_empty());
    assert_eq!(settings.sections.lock().unwrap().len(), 2, "Work is found by name, Fun is made, Empty is not");
    assert_eq!(
        *settings.assigned.lock().unwrap(),
        vec![
            json!({ "type": "assign", "agentId": "A1", "sectionId": "s0" }),
            json!({ "type": "assign", "agentId": "B1", "sectionId": "s2" }),
        ]
    );
    assert_eq!(*settings.flows.lock().unwrap(), vec![json!({ "routineId": "R1", "fromAgentId": "A1", "toAgentId": "B1", "instruction": "go" })]);
    assert_eq!(
        *settings.positions.lock().unwrap(),
        vec![
            json!({ "agentId": "A1", "nodeKey": "agent:B1", "x": 1, "y": 2 }),
            json!({ "agentId": "A1", "nodeKey": "routine:R1", "x": 3, "y": 4 }),
        ]
    );
    let broken = Settings { fail_flow: true, ..Settings::default() };
    settings_apply::apply_layout(&broken, &file, &agents, &map(&[("r", "R1")]), &mut warnings).await.unwrap();
    assert_eq!(warnings, vec![source_text("error.import.transferRoutineFlowSkipped", &[("reason", "Would loop.")])]);
}

// ---- server preferences ---------------------------------------------------------------------------------------

struct Prefs {
    refuse: Vec<&'static str>,
    set: Mutex<Vec<(String, Value)>>,
}

#[async_trait]
impl ServerPreferencePort for Prefs {
    fn get(&self, key: &str) -> Value {
        match key {
            "machineAlerts" => json!({ "enabled": true, "responsibleMemberId": "member-7" }),
            other => json!(format!("value of {other}")),
        }
    }
    async fn set(&self, key: &str, value: Value) -> PortOutcome<()> {
        if self.refuse.contains(&key) {
            return Err(Some("Invalid.".to_owned()));
        }
        self.set.lock().unwrap().push((key.to_owned(), value));
        Ok(())
    }
}

#[tokio::test]
async fn server_preferences_go_out_without_secrets_and_the_owner_level_only_for_the_owner() {
    let port = Prefs { refuse: vec![], set: Mutex::default() };
    let owner = server_preferences::read_server_preferences(&port, true);
    let member = server_preferences::read_server_preferences(&port, false);
    let keys: Vec<&str> = owner.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys.len(), 16);
    assert_eq!(keys.last(), Some(&"ownerNotificationLevel"));
    assert_eq!(member.as_object().unwrap().len(), 15);
    assert!(member.get("ownerNotificationLevel").is_none());
    assert_eq!(owner["machineAlerts"], json!({ "enabled": true, "responsibleMemberId": null }));
}

#[tokio::test]
async fn server_preferences_apply_in_order_and_count_the_refused() {
    let port = Prefs { refuse: vec!["personality", "turnLimits"], set: Mutex::default() };
    let file = json!({
        "turnLimits": 1, "personality": "x", "ownerNotificationLevel": "all", "timezone": null, "unknown": 1,
        "machineAlerts": { "enabled": true, "responsibleMemberId": "member-7" },
    });
    let mut warnings = Vec::new();
    server_preferences::apply_server_preferences(&port, &file, false, &mut warnings).await;
    let order: Vec<String> = port.set.lock().unwrap().iter().map(|(key, _)| key.clone()).collect();
    assert_eq!(order, vec!["timezone", "machineAlerts"], "no owner level for a member, no unknown key");
    assert_eq!(port.set.lock().unwrap()[1].1, json!({ "enabled": true, "responsibleMemberId": null }));
    assert_eq!(warnings, vec![source_text("error.import.transferServerPreferencesSkipped", &[("count", "2")])]);
    let owner = Prefs { refuse: vec![], set: Mutex::default() };
    server_preferences::apply_server_preferences(&owner, &file, true, &mut Vec::new()).await;
    let order: Vec<String> = owner.set.lock().unwrap().iter().map(|(key, _)| key.clone()).collect();
    assert_eq!(order, vec!["timezone", "personality", "ownerNotificationLevel", "machineAlerts", "turnLimits"]);
}

// ---- server identity ------------------------------------------------------------------------------------------

struct Identity {
    read: Mutex<Option<ServerIdentity>>,
    saved: Mutex<Vec<Value>>,
}

#[async_trait]
impl ServerIdentityPort for Identity {
    fn read(&self) -> Option<ServerIdentity> {
        self.read.lock().unwrap().take()
    }
    async fn save(&self, input: Value) -> PortOutcome<Value> {
        self.saved.lock().unwrap().push(input);
        Ok(Value::Null)
    }
}

const PNG: [u8; 12] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4];

fn archive_of(root: &Path, files: Vec<(&str, Vec<u8>)>) -> codebot_app_catalog::import::archive::Archive {
    let entries = files
        .into_iter()
        .map(|(name, bytes)| zip::ZipEntry { name: name.to_owned(), read: Box::new(move || Ok(bytes)), executable: None })
        .collect();
    let path = root.join("identity.zip");
    zip::write_zip(&path, entries, Box::new(zip::local_now_ms)).unwrap();
    let limits = codebot_instance_transfer::service::archive_limits();
    codebot_app_catalog::import::archive::read_archive(&path, &limits).unwrap()
}

#[tokio::test]
async fn the_identity_goes_out_with_its_logo_and_a_missing_logo_file_leaves_the_name() {
    let root = tempfile::tempdir().unwrap();
    let logo = root.path().join("logo.png");
    std::fs::write(&logo, PNG).unwrap();
    let port = Identity {
        read: Mutex::new(Some(ServerIdentity { name: "Team Server".into(), logo: Some(ServerLogo { path: logo, mime_type: "image/png".into() }) })),
        saved: Mutex::default(),
    };
    let mut entries = Vec::new();
    let (value, bytes) = identity::export_server_identity(&port, &mut entries).unwrap();
    assert_eq!((bytes, entries[0].name.as_str()), (12, "server/logo.png"));
    assert_eq!(value, json!({ "name": "Team Server", "logo": { "path": "server/logo.png", "mimeType": "image/png" } }));
    let gone = Identity {
        read: Mutex::new(Some(ServerIdentity { name: "Team Server".into(), logo: Some(ServerLogo { path: root.path().join("none.png"), mime_type: "image/png".into() }) })),
        saved: Mutex::default(),
    };
    let mut none = Vec::new();
    assert_eq!(identity::export_server_identity(&gone, &mut none), Some((json!({ "name": "Team Server", "logo": null }), 0)));
    assert!(none.is_empty());
    let nothing = Identity { read: Mutex::new(None), saved: Mutex::default() };
    assert!(identity::export_server_identity(&nothing, &mut none).is_none());
}

#[tokio::test]
async fn the_identity_comes_back_only_as_a_checked_picture_and_name() {
    let root = tempfile::tempdir().unwrap();
    let archive = archive_of(root.path(), vec![("server/logo.png", PNG.to_vec()), ("other/logo.png", PNG.to_vec()), ("server/fake.png", b"not a picture".to_vec())]);
    let port = Identity { read: Mutex::new(None), saved: Mutex::default() };
    let mut warnings = Vec::new();
    let value = json!({ "name": "Team Server", "logo": { "path": "server/logo.png", "mimeType": "image/png" } });
    identity::import_server_identity(&port, &archive, &value, &mut warnings).await;
    assert!(warnings.is_empty());
    assert_eq!(port.saved.lock().unwrap()[0], json!({ "serverName": "Team Server", "logo": { "mimeType": "image/png", "bytes": PNG.to_vec() } }));
    // A logo outside `server/`, or an unsafe path, is not read: the name still goes in.
    for path in ["other/logo.png", "server/../other/logo.png", "/server/logo.png"] {
        let value = json!({ "name": "Team Server", "logo": { "path": path, "mimeType": "image/png" } });
        identity::import_server_identity(&port, &archive, &value, &mut warnings).await;
    }
    assert!(warnings.is_empty());
    assert!(port.saved.lock().unwrap()[1..].iter().all(|input| input.get("logo").is_none()));
    // Bytes that are not the named picture, a short name and a name that is not text.
    let fake = json!({ "name": "Team Server", "logo": { "path": "server/fake.png", "mimeType": "image/png" } });
    identity::import_server_identity(&port, &archive, &fake, &mut warnings).await;
    identity::import_server_identity(&port, &archive, &json!({ "name": "Abc" }), &mut warnings).await;
    identity::import_server_identity(&port, &archive, &json!({ "name": "   " }), &mut warnings).await;
    identity::import_server_identity(&port, &archive, &json!({ "name": 5 }), &mut warnings).await;
    assert_eq!(
        warnings,
        vec![
            skipped("Team Server", &source_text("error.team.logoInvalid", &[])),
            skipped("Abc", "Server name must contain at least 6 characters."),
            skipped("   ", "serverName is required."),
        ]
    );
    assert_eq!(port.saved.lock().unwrap().len(), 4);
}

// ---- the identity and preferences through the service ---------------------------------------------------------

struct Fixed(Mutex<Vec<(String, Value)>>);

#[async_trait]
impl ServerPreferencePort for Fixed {
    fn get(&self, key: &str) -> Value {
        json!(format!("v-{key}"))
    }
    async fn set(&self, key: &str, value: Value) -> PortOutcome<()> {
        self.0.lock().unwrap().push((key.to_owned(), value));
        Ok(())
    }
}

#[tokio::test]
async fn only_the_owner_imports_the_identity_and_the_preferences_need_their_flag() {
    let root = tempfile::tempdir().unwrap();
    let source = world(root.path(), "source");
    let id = seed(&source, "Ada");
    let logo = root.path().join("logo.png");
    std::fs::write(&logo, PNG).unwrap();
    let identity_port = Arc::new(Identity {
        read: Mutex::new(None),
        saved: Mutex::default(),
    });
    let prefs = Arc::new(Fixed(Mutex::default()));
    let extras = |identity: Arc<Identity>, prefs: Arc<Fixed>| TransferExtras {
        server_identity: Some(identity),
        server_preferences: Some(prefs),
        owner_member_id: Some(Arc::new(|| Some("owner-1".to_owned()))),
    };
    // Export for a member who is not the owner has no owner level; with the flag off nothing is read.
    *identity_port.read.lock().unwrap() = Some(ServerIdentity { name: "Team Server".into(), logo: Some(ServerLogo { path: logo, mime_type: "image/png".into() }) });
    let exporting = InstanceTransfer::new(InstanceTransferOptions {
        services: source.service.services().clone(),
        shared_root: source.shared.clone(),
        upload_directory: None,
        app_version: "1".into(),
    })
    .with_extras(extras(identity_port.clone(), prefs.clone()));
    let zip_path = root.path().join("with-server.zip");
    let input = json!({ "agentIds": [id], "includeFiles": false, "includeSettings": false, "includeServerPreferences": true });
    let limits = codebot_instance_transfer::service::archive_limits();
    exporting.prepare_export_for(&input, &limits, Some("member-9")).await.unwrap().write(&zip_path).await.unwrap();
    let staged = exporting.stage(&zip_path, "owner-1", false, limits.clone()).await.unwrap();
    assert_eq!((staged["hasServerPreferences"].clone(), staged["hasSettings"].clone()), (json!(true), json!(false)));
    let keys = json!(["agent-1"]);
    // Not the owner of the target, or the flag off: no identity, no preferences.
    for (owner, flag) in [("member-9", true), ("owner-1", false)] {
        let target = InstanceTransfer::new(InstanceTransferOptions {
            services: world(root.path(), "t1").service.services().clone(),
            shared_root: root.path().join("t1-shared"),
            upload_directory: None,
            app_version: "1".into(),
        });
        let saved = Arc::new(Identity { read: Mutex::new(None), saved: Mutex::default() });
        let stored = Arc::new(Fixed(Mutex::default()));
        let target = target.with_extras(extras(saved.clone(), stored.clone()));
        let preview = target.stage(&zip_path, owner, false, limits.clone()).await.unwrap();
        let apply = json!({ "token": preview["token"], "keys": keys, "includeSettings": false, "includeServerPreferences": flag });
        target.apply(&apply, owner, None).await.unwrap();
        if !flag {
            assert!(saved.saved.lock().unwrap().is_empty() && stored.0.lock().unwrap().is_empty());
        } else {
            assert!(saved.saved.lock().unwrap().is_empty(), "a member does not set the identity");
            let applied: Vec<String> = stored.0.lock().unwrap().iter().map(|(key, _)| key.clone()).collect();
            assert!(!applied.contains(&"ownerNotificationLevel".to_owned()) && applied.len() == 14 + 1);
        }
    }
    // The owner with the flag: both go in. The exporter was a member, so the file has no owner level.
    let target = InstanceTransfer::new(InstanceTransferOptions {
        services: world(root.path(), "t2").service.services().clone(),
        shared_root: root.path().join("t2-shared"),
        upload_directory: None,
        app_version: "1".into(),
    });
    let saved = Arc::new(Identity { read: Mutex::new(None), saved: Mutex::default() });
    let stored = Arc::new(Fixed(Mutex::default()));
    let target = target.with_extras(extras(saved.clone(), stored.clone()));
    let preview = target.stage(&zip_path, "owner-1", false, limits).await.unwrap();
    let apply = json!({ "token": preview["token"], "keys": keys, "includeSettings": false, "includeServerPreferences": true });
    target.apply(&apply, "owner-1", None).await.unwrap();
    assert_eq!(saved.saved.lock().unwrap().len(), 1);
    assert_eq!(saved.saved.lock().unwrap()[0]["serverName"], "Team Server");
    assert_eq!(stored.0.lock().unwrap().len(), 15);
}

// ---- the upload limit -----------------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn an_uploaded_file_is_dropped_after_30_minutes_and_a_chosen_one_never() {
    let root = tempfile::tempdir().unwrap();
    let (source, zip) = {
        let source = world(root.path(), "source");
        let id = seed(&source, "Ada");
        let zip = root.path().join("up.zip");
        export(&source, &[&id], &zip).await;
        (source, zip)
    };
    let limits = codebot_instance_transfer::service::archive_limits();
    let target = world(root.path(), "target").service;
    let temporary = root.path().join("temporary.zip");
    std::fs::copy(&zip, &temporary).unwrap();
    let first = target.stage(&temporary, "member", true, limits.clone()).await.unwrap();
    let chosen = target.stage(&zip, "local", false, limits.clone()).await.unwrap();
    assert_eq!(target.staged_count(), 2);
    tokio::time::sleep(std::time::Duration::from_millis(30 * 60_000 - 1)).await;
    assert_eq!(target.staged_count(), 2, "not yet");
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    assert_eq!(target.staged_count(), 1, "the uploaded file is gone, the chosen one stays");
    assert!(!temporary.exists(), "its file is removed");
    let gone = target.apply(&json!({ "token": first["token"], "keys": ["agent-1"], "includeSettings": false }), "member", None).await;
    assert_eq!(gone.unwrap_err().message, text("error.import.exportClosed"));
    tokio::time::sleep(std::time::Duration::from_secs(24 * 3600)).await;
    assert_eq!(target.staged_count(), 1);
    target.discard(chosen["token"].as_str().unwrap(), "local");
    drop(source);
}

#[tokio::test(start_paused = true)]
async fn a_replaced_or_applied_upload_is_not_dropped_again() {
    let root = tempfile::tempdir().unwrap();
    let source = world(root.path(), "source");
    let id = seed(&source, "Ada");
    let zip = root.path().join("up.zip");
    export(&source, &[&id], &zip).await;
    let limits = codebot_instance_transfer::service::archive_limits();
    let target = world(root.path(), "target").service;
    let (one, two) = (root.path().join("one.zip"), root.path().join("two.zip"));
    std::fs::copy(&zip, &one).unwrap();
    std::fs::copy(&zip, &two).unwrap();
    target.stage(&one, "member", true, limits.clone()).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(20 * 60)).await;
    // A new stage of the same owner replaces the first (its file goes at once); the first timer must not touch it.
    let second = target.stage(&two, "member", true, limits).await.unwrap();
    assert!(!one.exists());
    tokio::time::sleep(std::time::Duration::from_secs(11 * 60)).await;
    assert_eq!((target.staged_count(), two.exists()), (1, true), "the first timer ended, the second one is running");
    target.discard(second["token"].as_str().unwrap(), "member");
    assert!(!two.exists());
}

// ---- remote servers -------------------------------------------------------------------------------------------

#[derive(Default)]
struct Remote {
    capabilities: Vec<&'static str>,
    staged: Mutex<Vec<usize>>,
    requests: Mutex<Vec<(String, String, Option<Value>)>>,
    download: Option<Vec<u8>>,
}

#[async_trait]
impl RemoteServers for Remote {
    async fn supports_capability(&self, _: &str, capability: &str) -> bool {
        self.capabilities.contains(&capability)
    }
    async fn request(&self, server_id: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
        self.requests.lock().unwrap().push((server_id.to_owned(), path.to_owned(), init.body));
        Ok(match path {
            "/v1/instance-transfer/apply" | "/v1/instance-transfer-full-copy/apply" => {
                json!({ "agents": [{ "agentId": "h1", "name": "Ada" }], "skipped": [], "signIn": [], "warnings": ["from host"] })
            }
            "/v1/agents" => json!([{ "id": "h1", "name": "Ada" }, { "id": "h2", "name": "Other" }]),
            "/v1/instance-transfer/summary" => json!({ "agents": [] }),
            _ => Value::Null,
        })
    }
    async fn stage_instance_transfer(&self, _: &str, bytes: Vec<u8>) -> Result<Value, ServiceError> {
        self.staged.lock().unwrap().push(bytes.len());
        Ok(json!({ "token": "t-1", "agents": [{ "key": "agent-1", "name": "Ada" }], "warnings": ["preview"] }))
    }
    async fn download_instance_transfer(&self, _: &str, _: Value) -> Result<Vec<u8>, ServiceError> {
        self.download.clone().ok_or_else(|| ServiceError::new("No file."))
    }
}

fn with_remote(world: &World, remote: Remote) -> Arc<Remote> {
    let remote = Arc::new(remote);
    world.service.services().install_servers(remote.clone());
    remote
}

fn remote_scope(server: &str, payload: Value) -> Value {
    json!({ "serverId": server, "payload": payload })
}

#[tokio::test]
async fn every_remote_call_needs_the_capability() {
    let root = tempfile::tempdir().unwrap();
    let world = world(root.path(), "a");
    let _ = with_remote(&world, Remote::default());
    let unsupported = source_text("error.team.instanceTransferUnsupported", &[]);
    let export = json!({ "agentIds": ["a"], "includeFiles": true, "includeSettings": true });
    let apply = json!({ "token": "t", "keys": ["k"], "includeSettings": true });
    for (method, payload) in [
        ("instance-transfer:summary", Value::Null),
        ("instance-transfer:export", export),
        ("instance-transfer:choose", Value::Null),
        ("instance-transfer:apply", apply),
        ("instance-transfer:discard", json!("t")),
    ] {
        let answer = world.channels.call(method, remote_scope("remote-1", payload)).await;
        assert_eq!(answer.unwrap_err().message, unsupported, "{method}");
    }
    // No dialog was shown for a refused remote export or choose.
    assert_eq!(*world.shell.dialogs.lock().unwrap(), 0);
    // Copy to or from a server without the capability: nothing is staged or applied, and no folder stays.
    for (from, to) in [("remote-1", "local"), ("local", "remote-1"), ("remote-1", "remote-2")] {
        let copy = json!({ "fromServerId": from, "agentIds": ["a"] });
        let answer = world.channels.call("instance-transfer:copy", remote_scope(to, copy)).await;
        assert!(answer.is_err(), "{from} to {to}");
    }
}

#[tokio::test]
async fn a_remote_file_must_be_a_real_zip_under_100_mb() {
    let root = tempfile::tempdir().unwrap();
    let world = world(root.path(), "a");
    let remote = with_remote(&world, Remote { capabilities: vec!["instance-transfer-v1"], ..Remote::default() });
    let empty = root.path().join("empty.zip");
    std::fs::write(&empty, b"").unwrap();
    *world.shell.open.lock().unwrap() = Some(empty);
    let answer = world.channels.call("instance-transfer:choose", remote_scope("remote-1", Value::Null)).await;
    assert_eq!(answer.unwrap_err().message, text("error.import.chooseZip"));
    let folder = root.path().join("folder.zip");
    std::fs::create_dir_all(&folder).unwrap();
    *world.shell.open.lock().unwrap() = Some(folder);
    let answer = world.channels.call("instance-transfer:choose", remote_scope("remote-1", Value::Null)).await;
    assert_eq!(answer.unwrap_err().message, text("error.import.chooseZip"));
    let big = root.path().join("big.zip");
    let file = std::fs::File::create(&big).unwrap();
    file.set_len(100 * 1024 * 1024 + 1).unwrap();
    *world.shell.open.lock().unwrap() = Some(big);
    let answer = world.channels.call("instance-transfer:choose", remote_scope("remote-1", Value::Null)).await;
    assert_eq!(answer.unwrap_err().message, text("error.import.transferRemoteTooLarge"));
    assert!(remote.staged.lock().unwrap().is_empty());
    // A canceled dialog is no file and no error.
    *world.shell.open.lock().unwrap() = None;
    let none = world.channels.call("instance-transfer:choose", remote_scope("remote-1", Value::Null)).await.unwrap();
    assert_eq!(none, Value::Null);
}

#[tokio::test]
async fn a_copy_to_a_joined_server_stages_applies_and_merges_the_warnings() {
    let root = tempfile::tempdir().unwrap();
    let world = world(root.path(), "a");
    let id = seed(&world, "Ada");
    let remote = with_remote(&world, Remote { capabilities: vec!["instance-transfer-v1"], ..Remote::default() });
    let copy = json!({ "fromServerId": "local", "agentIds": [id] });
    let result = world.channels.call("instance-transfer:copy", remote_scope("remote-1", copy.clone())).await.unwrap();
    assert_eq!(result["agents"], json!([{ "id": "h1", "name": "Ada" }]), "the host's own list gives the agents");
    assert_eq!(result["warnings"], json!(["preview", "from host"]));
    assert_eq!(remote.staged.lock().unwrap().len(), 1);
    let requests = remote.requests.lock().unwrap().clone();
    let apply = requests.iter().find(|request| request.1 == "/v1/instance-transfer/apply").unwrap();
    let body = apply.2.clone().unwrap();
    assert_eq!((body["token"].clone(), body["keys"].clone(), body["includeSettings"].clone()), (json!("t-1"), json!(["agent-1"]), json!(true)));
    assert!(body.get("includeServerPreferences").is_none(), "the old route has no such field");
    // A host with the full-copy capability gets the full-copy route and the flag.
    let full = with_remote(&world, Remote { capabilities: vec!["instance-transfer-v1", "instance-transfer-full-copy-v1"], ..Remote::default() });
    world.channels.call("instance-transfer:copy", remote_scope("remote-1", copy)).await.unwrap();
    let requests = full.requests.lock().unwrap().clone();
    let apply = requests.iter().find(|request| request.1 == "/v1/instance-transfer-full-copy/apply").unwrap();
    assert_eq!(apply.2.clone().unwrap()["includeServerPreferences"], json!(false));
}

#[tokio::test]
async fn a_copy_from_a_joined_server_needs_its_file() {
    let root = tempfile::tempdir().unwrap();
    let world = world(root.path(), "a");
    let _ = with_remote(&world, Remote { capabilities: vec!["instance-transfer-v1"], download: None, ..Remote::default() });
    let copy = json!({ "fromServerId": "remote-1", "agentIds": ["a"] });
    let answer = world.channels.call("instance-transfer:copy", remote_scope("local", copy.clone())).await;
    assert_eq!(answer.unwrap_err().message, "No file.");
    // A file that is not a transfer file is refused when its settings are cut down.
    let _ = with_remote(&world, Remote { capabilities: vec!["instance-transfer-v1"], download: Some(b"not a zip".to_vec()), ..Remote::default() });
    let answer = world.channels.call("instance-transfer:copy", remote_scope("local", copy)).await;
    assert!(answer.is_err());
}

#[cfg(unix)]
#[test]
fn the_copy_folder_and_its_files_are_private_and_the_folder_always_goes() {
    use codebot_instance_transfer::remote::{CopyFolder, write_private};
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let path;
    {
        let folder = CopyFolder::new(root.path()).unwrap();
        path = folder.path().to_owned();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o700);
        let file = path.join("agents.zip");
        write_private(&file, b"zip").unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(write_private(&file, b"again").is_err(), "an existing file is never overwritten");
        assert_eq!(std::fs::read(&file).unwrap(), b"zip");
    }
    assert!(!path.exists(), "the folder is removed with its owner value, also on an error path");
}

struct Unreadable;

#[async_trait]
impl AgentService for Unreadable {
    async fn save_custom_provider_settings(&self, _: Value) -> Result<Value, ServiceError> {
        panic!("nothing may be saved when the list cannot be read");
    }
    async fn save_mcp_server(&self, _: Value) -> Result<Vec<Value>, ServiceError> {
        panic!("nothing may be saved when the list cannot be read");
    }
    async fn list_mcp_servers(&self) -> Result<Vec<Value>, ServiceError> {
        Err(ServiceError::new("unreadable"))
    }
}

#[tokio::test]
async fn a_list_that_cannot_be_read_leaves_its_step_out() {
    let file = json!({
        "customProviders": [{ "id": "p", "name": "P", "baseUrl": "http://a", "models": [] }],
        "customAgents": [{ "id": "a", "name": "A", "command": "x", "args": [], "envNames": [] }],
        "mcpServers": [{ "name": "M" }],
    });
    let mut warnings = Vec::new();
    settings_apply::apply_providers(&Unreadable, &file, &mut warnings).await;
    let reason = "The saved list could not be read, so nothing was imported over it.";
    assert_eq!(warnings, vec![skipped("Custom providers", reason), skipped("Custom agents", reason), skipped("MCP servers", reason)]);
    // Nothing to import: nothing to report.
    let mut none = Vec::new();
    settings_apply::apply_providers(&Unreadable, &json!({}), &mut none).await;
    assert!(none.is_empty());
}

// ---- the parts routes -----------------------------------------------------------------------------------------

use codebot_instance_transfer::remote_chunks::{CHUNK_BYTES, download_in_parts, sha256_hex, upload_in_parts};

#[derive(Default)]
struct Parts {
    sent: Mutex<Vec<(u64, String, usize)>>,
    tries: Mutex<u32>,
    fail_sends: u32,
    fail_reference: Option<&'static str>,
    refuse: bool,
    posts: Mutex<Vec<String>>,
    received: Vec<u64>,
    export: Vec<Vec<u8>>,
    bad_whole: bool,
}

#[async_trait]
impl RemoteServers for Parts {
    async fn request(&self, _: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
        self.posts.lock().unwrap().push(path.to_owned());
        Ok(match path {
            "/v1/instance-transfer-chunks/upload/begin" => json!({ "uploadId": "u1", "chunkBytes": 4, "received": self.received, "echo": init.body }),
            "/v1/instance-transfer-chunks/upload/finish" => json!({ "token": "t", "agents": [] }),
            "/v1/instance-transfer-chunks/export/begin" | "/v1/instance-transfer-full-copy/export/begin" => {
                let whole: Vec<u8> = self.export.concat();
                let digest = if self.bad_whole { "0".repeat(64) } else { sha256_hex(&whole) };
                json!({ "exportId": "e1", "size": whole.len(), "sha256": digest, "chunkBytes": 4,
                    "chunks": self.export.iter().map(|part| sha256_hex(part)).collect::<Vec<_>>(), "warnings": ["w"], "body": init.body })
            }
            _ => Value::Null,
        })
    }
    async fn send_instance_transfer_part(&self, _: &str, part: Value, bytes: Vec<u8>, on_progress: Option<Box<dyn Fn(u64) + Send + Sync>>) -> Result<(), ServiceError> {
        let mut tries = self.tries.lock().unwrap();
        *tries += 1;
        if self.refuse {
            return Err(ServiceError::with_reference("no", "http/413/too_large"));
        }
        if *tries <= self.fail_sends {
            return Err(match self.fail_reference {
                Some(reference) => ServiceError::with_reference("again", reference),
                None => ServiceError::new("again"),
            });
        }
        if let Some(report) = on_progress {
            report(bytes.len() as u64 / 2);
            report(bytes.len() as u64);
        }
        self.sent.lock().unwrap().push((part["index"].as_u64().unwrap(), part["sha256"].as_str().unwrap().to_owned(), bytes.len()));
        Ok(())
    }
    async fn read_instance_transfer_part(&self, _: &str, _: &str, index: u32) -> Result<Vec<u8>, ServiceError> {
        Ok(self.export[index as usize].clone())
    }
}

#[tokio::test(start_paused = true)]
async fn an_upload_in_parts_skips_what_the_host_has_and_retries_what_fails() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("t.zip");
    std::fs::write(&file, b"0123456789").unwrap();
    let remote = Parts { received: vec![1], fail_sends: 2, ..Parts::default() };
    let preview = upload_in_parts(&remote, "s", &file).await.unwrap();
    assert_eq!(preview["token"], "t");
    let sent = remote.sent.lock().unwrap().clone();
    assert_eq!(sent, vec![(0, sha256_hex(b"0123"), 4), (2, sha256_hex(b"89"), 2)], "part 1 was there, the last part is short");
    assert_eq!(*remote.tries.lock().unwrap(), 4, "two failures, then both parts");
    // A refusal is not tried again; an empty file is not sent at all.
    let refuse = Parts { refuse: true, ..Parts::default() };
    assert!(upload_in_parts(&refuse, "s", &file).await.is_err());
    assert_eq!(*refuse.tries.lock().unwrap(), 1);
    let empty = root.path().join("e.zip");
    std::fs::write(&empty, b"").unwrap();
    assert_eq!(upload_in_parts(&remote, "s", &empty).await.unwrap_err().message, text("error.import.chooseZip"));
    // A 429 and a 500 are tried again, a protocol error is not.
    for (reference, tries) in [("http/429", 4), ("http/500", 4), ("code/protocol_error", 1)] {
        let flaky = Parts { fail_sends: 99, fail_reference: Some(reference), ..Parts::default() };
        assert!(upload_in_parts(&flaky, "s", &file).await.is_err());
        assert_eq!(*flaky.tries.lock().unwrap(), tries, "{reference}");
    }
    // Four failures in a row end it.
    let broken = Parts { fail_sends: 99, ..Parts::default() };
    assert_eq!(upload_in_parts(&broken, "s", &file).await.unwrap_err().message, "again");
    assert_eq!(*broken.tries.lock().unwrap(), 4);
}

/// `progressReporter`: the start (what the host has) and the end of each part are always reported; the counts that
/// come within 200 ms of the last report are dropped; the payload is `{ serverId, sent, total }` (the event
/// `instance-transfer:upload-progress`).
#[tokio::test]
async fn an_upload_in_parts_reports_progress_like_ts() {
    use codebot_instance_transfer::remote_chunks::upload_in_parts_with_progress;
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("t.zip");
    std::fs::write(&file, b"0123456789").unwrap();
    let remote = Parts { received: vec![1], ..Parts::default() };
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = std::sync::Arc::clone(&seen);
    let report: codebot_instance_transfer::remote_chunks::UploadProgress = std::sync::Arc::new(move |sent, total| sink.lock().unwrap().push((sent, total)));
    upload_in_parts_with_progress(&remote, "s", &file, Some(report)).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![(4, 10), (8, 10), (10, 10)]);
}

#[tokio::test]
async fn a_download_in_parts_checks_every_part_and_the_whole_file() {
    let root = tempfile::tempdir().unwrap();
    let remote = Parts { export: vec![b"0123".to_vec(), b"89".to_vec()], ..Parts::default() };
    let target = root.path().join("out.zip");
    let warnings = download_in_parts(&remote, "s", &json!({ "agentIds": ["a"] }), &target, false).await.unwrap();
    assert_eq!(warnings, vec!["w".to_owned()]);
    assert_eq!(std::fs::read(&target).unwrap(), b"012389");
    assert!(!root.path().join("out.zip.part").exists());
    assert_eq!(remote.posts.lock().unwrap().last().unwrap(), "/v1/instance-transfer-chunks/export/done");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // The full-copy route is used for a host that has the capability.
    download_in_parts(&remote, "s", &json!({ "agentIds": ["a"], "includeFiles": true }), &root.path().join("b.zip"), true).await.unwrap();
    assert!(remote.posts.lock().unwrap().iter().any(|path| path == "/v1/instance-transfer-full-copy/export/begin"));
    // A whole file that does not match its hash leaves no file and still tells the host it is done.
    let bad = Parts { export: vec![b"0123".to_vec()], bad_whole: true, ..Parts::default() };
    let none = root.path().join("bad.zip");
    let answer = download_in_parts(&bad, "s", &json!({}), &none, false).await;
    assert_eq!(answer.unwrap_err().message, text("error.import.transferPartInvalid"));
    assert!(!none.exists() && !root.path().join("bad.zip.part").exists());
    assert_eq!(bad.posts.lock().unwrap().last().unwrap(), "/v1/instance-transfer-chunks/export/done");
}

// ---- the host of the parts routes ------------------------------------------------------------------------------

/// Another computer: each request of the app goes to the transfer of that computer, in the name of one admin there.
struct Joined(Arc<InstanceTransfer>);

const ADMIN: &str = "member-ann";

#[async_trait]
impl RemoteServers for Joined {
    async fn supports_capability(&self, _: &str, _: &str) -> bool {
        true
    }
    async fn request(&self, _: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
        let body = init.body.unwrap_or_default();
        let id = |name: &str| body[name].as_str().unwrap_or_default().to_owned();
        let answer = match path {
            "/v1/agents" => return self.0.services().agents().list_agents().await.map(Value::from),
            "/v1/instance-transfer-chunks/upload/begin" => {
                self.0.begin_upload(body["size"].as_u64().unwrap(), &id("sha256"), ADMIN).await
            }
            "/v1/instance-transfer-chunks/upload/finish" => self.0.finish_upload(&id("uploadId"), ADMIN).await,
            "/v1/instance-transfer-chunks/export/begin" => self.0.begin_export(&body, ADMIN).await,
            "/v1/instance-transfer-chunks/export/done" => {
                self.0.finish_export(&id("exportId"), ADMIN);
                Ok(Value::Null)
            }
            "/v1/instance-transfer-full-copy/apply" => {
                let actor = json!({ "id": ADMIN, "name": "Ann" });
                self.0.apply_for(&body, ADMIN, body["timezone"].as_str(), Some(actor)).await.map(|mut result| {
                    let made = result["agents"].as_array().unwrap().iter();
                    result["agents"] = made.map(|agent| json!({ "agentId": agent["id"], "name": agent["name"] })).collect();
                    result
                })
            }
            other => panic!("{other}"),
        };
        answer.map_err(|error| ServiceError::new(error.message))
    }
    async fn send_instance_transfer_part(
        &self,
        _: &str,
        part: Value,
        bytes: Vec<u8>,
        _: Option<Box<dyn Fn(u64) + Send + Sync>>,
    ) -> Result<(), ServiceError> {
        let (id, digest) = (part["uploadId"].as_str().unwrap(), part["sha256"].as_str().unwrap());
        let written = self.0.write_part(id, part["index"].as_u64().unwrap(), digest, bytes, ADMIN).await;
        written.map(drop).map_err(|error| ServiceError::new(error.message))
    }
    async fn read_instance_transfer_part(&self, _: &str, id: &str, index: u32) -> Result<Vec<u8>, ServiceError> {
        self.0.read_part(id, index.into(), ADMIN).await.map_err(|error| ServiceError::new(error.message))
    }
}

/// Bytes that a zip cannot make smaller.
fn noise(length: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_u32;
    let next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as u8
    };
    std::iter::repeat_with(next).take(length).collect()
}

/// An agent whose transfer file has two parts.
fn seed_large(world: &World, name: &str) -> String {
    let id = seed(world, name);
    std::fs::write(world.folder.join("agents").join(name).join("film.mp4"), noise(CHUNK_BYTES as usize + 1)).unwrap();
    id
}

fn uploads(world: &World) -> usize {
    std::fs::read_dir(world.folder.join("uploads")).map_or(0, Iterator::count)
}

#[tokio::test]
async fn an_agent_goes_to_another_computer_and_comes_back_in_parts() {
    let root = tempfile::tempdir().unwrap();
    let (here, there) = (world(root.path(), "here"), world(root.path(), "there"));
    let id = seed_large(&here, "Ada");
    here.service.services().install_servers(Arc::new(Joined(Arc::clone(&there.service))));
    let copy = |from: &str, id: &str, to: &str| {
        json!({ "serverId": to, "payload": { "fromServerId": from, "agentIds": [id] } })
    };
    let result = here.channels.call("instance-transfer:copy", copy("local", &id, "joined")).await.unwrap();
    assert_eq!((&result["agents"][0]["name"], &result["skipped"]), (&json!("Ada"), &json!([])), "{result}");
    let made = result["agents"][0]["id"].as_str().unwrap().to_owned();
    let film = |world: &World, id: &str| std::fs::read(world.folder.join("agents").join(id).join("film.mp4")).unwrap();
    assert!(film(&there, &made) == noise(CHUNK_BYTES as usize + 1));
    assert_eq!(there.agents.list_memories(&made).await.unwrap()[0]["text"], "Likes tea.");
    assert_eq!(there.agents.list_routines(&made).await.unwrap()[0]["name"], "Daily");

    let back = here.channels.call("instance-transfer:copy", copy("joined", &made, "local")).await.unwrap();
    let back = back["agents"][0]["id"].as_str().unwrap().to_owned();
    assert!(film(&here, &back) == noise(CHUNK_BYTES as usize + 1));
    assert_eq!((uploads(&here), uploads(&there)), (0, 0), "no file stays");
}

#[tokio::test]
async fn an_upload_belongs_to_one_person_and_goes_on_where_it_stopped() {
    let root = tempfile::tempdir().unwrap();
    let world = world(root.path(), "a");
    let id = seed_large(&world, "Ada");
    let zip = root.path().join("transfer.zip");
    export(&world, &[&id], &zip).await;
    let zip = std::fs::read(zip).unwrap();
    let (size, digest) = (zip.len() as u64, sha256_hex(&zip));
    let parts: Vec<&[u8]> = zip.chunks(CHUNK_BYTES as usize).collect();
    assert_eq!(parts.len(), 2);
    let host = &world.service;
    let send = async |upload: &str, index: usize, part: &[u8], owner: &str| {
        host.write_part(upload, index as u64, &sha256_hex(part), part.to_vec(), owner).await.map_err(|error| error.message)
    };
    let (closed, invalid) = (text("error.import.transferPartsClosed"), text("error.import.transferPartInvalid"));
    let refusal = |answer: Result<Value, codebot_app_catalog::error::ChannelError>| answer.unwrap_err().message;

    assert_eq!(refusal(host.begin_upload(0, &digest, "ann").await), text("error.import.transferNotFile"));
    assert_eq!(refusal(host.begin_upload(1 << 31, &digest, "ann").await), text("error.import.transferTooLarge"));
    let begun = host.begin_upload(size, &digest, "ann").await.unwrap();
    assert_eq!((&begun["chunkBytes"], &begun["received"]), (&json!(CHUNK_BYTES), &json!([])));
    let upload = begun["uploadId"].as_str().unwrap().to_owned();
    assert_eq!(send(&upload, 0, parts[0], "ben").await.unwrap_err(), closed, "the upload of another person");
    assert_eq!(send(&upload, 1, parts[0], "ann").await.unwrap_err(), invalid, "not the size of the last part");
    assert_eq!(send(&upload, 2, parts[1], "ann").await.unwrap_err(), invalid, "a part that the file does not have");
    let damaged = host.write_part(&upload, 0, &digest, parts[0].to_vec(), "ann").await;
    assert_eq!(damaged.unwrap_err().message, invalid, "another digest");
    assert_eq!(send(&upload, 0, parts[0], "ann").await.unwrap(), CHUNK_BYTES);
    assert_eq!(refusal(host.finish_upload(&upload, "ann").await), invalid, "a part is missing");

    let again = host.begin_upload(size, &digest, "ann").await.unwrap();
    assert_eq!(again, json!({ "uploadId": upload, "chunkBytes": CHUNK_BYTES, "received": [0] }));
    assert_eq!(send(&upload, 1, parts[1], "ann").await.unwrap(), size);
    let preview = host.finish_upload(&upload, "ann").await.unwrap();
    assert_eq!(preview["agents"][0]["name"], "Ada");
    assert_eq!(host.finish_upload(&upload, "ann").await.unwrap(), preview, "a computer that missed the answer");
    assert_eq!(refusal(host.finish_upload(&upload, "ben").await), closed);
    let whole = host.begin_upload(size, &digest, "ann").await.unwrap();
    assert_eq!(whole, json!({ "uploadId": upload, "chunkBytes": CHUNK_BYTES, "received": [0, 1] }));
    assert_eq!(uploads(&world), 1);
    host.discard(preview["token"].as_str().unwrap(), "ann");
    assert_eq!(uploads(&world), 0);
    assert_eq!(refusal(host.finish_upload(&upload, "ann").await), closed);

    let other = sha256_hex(b"other");
    let begun = host.begin_upload(size, &other, "ann").await.unwrap();
    let upload = begun["uploadId"].as_str().unwrap();
    for (index, part) in parts.iter().enumerate() {
        send(upload, index, part, "ann").await.unwrap();
    }
    assert_eq!(refusal(host.finish_upload(upload, "ann").await), invalid, "not the file of the digest");
    assert_eq!(uploads(&world), 0);
    let begun = host.begin_upload(size, &digest, "ann").await.unwrap();
    host.begin_upload(size, &other, "ben").await.unwrap();
    assert_eq!(uploads(&world), 2);
    host.abort_upload(begun["uploadId"].as_str().unwrap(), "ben").await;
    assert_eq!(uploads(&world), 2, "only its person ends an upload");
    host.abort_upload(begun["uploadId"].as_str().unwrap(), "ann").await;
    assert_eq!(uploads(&world), 1);
}

#[tokio::test]
async fn a_file_that_goes_or_comes_as_a_whole_has_a_limit() {
    let root = tempfile::tempdir().unwrap();
    let (here, there) = (world(root.path(), "here"), world(root.path(), "there"));
    let id = seed(&here, "Ada");
    let input = json!({ "agentIds": [id], "includeFiles": true, "includeSettings": false });
    let zip = here.service.export_whole(&input, ADMIN).await.unwrap();
    let preview = there.service.stage_whole(zip, ADMIN).await.unwrap();
    assert_eq!(preview["agents"][0]["name"], "Ada");
    assert_eq!((uploads(&here), uploads(&there)), (0, 1));
    assert!(there.service.stage_whole(b"no zip".to_vec(), "ben").await.is_err());
    assert_eq!(uploads(&there), 1, "a file that is no transfer goes away");
    let film = std::fs::File::create(here.folder.join("agents/Ada/film.mp4")).unwrap();
    film.set_len(100 * 1024 * 1024).unwrap();
    let refused = here.service.export_whole(&input, ADMIN).await.unwrap_err();
    assert_eq!(refused.message, text("error.import.transferRemoteTooLarge"));
}
