//! The agent import against `tests/fixtures/agent-import.json`, which `tools/record-import.ts` records from the
//! TypeScript `AgentImportService` with fake agents and a fake skill library: the same exports, the same steps, the
//! same previews, errors, results, service calls and files.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base64::Engine;
use codebot_app_catalog::import::service::{AgentImportService, Caller};
use codebot_app_services::{AgentService, AppServices, AvatarImage, HostService, ServiceError, SkillService};
use serde_json::{Value, json};

type Log = Arc<Mutex<Vec<Value>>>;

struct World {
    root: PathBuf,
    log: Log,
    agents: Mutex<u32>,
    workspaces: Mutex<BTreeMap<String, PathBuf>>,
    library: Mutex<Vec<Value>>,
}

fn tree(folder: &Path) -> Value {
    fn walk(base: &Path, path: &Path, out: &mut serde_json::Map<String, Value>) {
        let mut names: Vec<_> = std::fs::read_dir(path).unwrap().map(|entry| entry.unwrap().path()).collect();
        names.sort();
        for full in names {
            if full.is_dir() {
                walk(base, &full, out);
            } else {
                let name = full.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                out.insert(name, json!(std::fs::read_to_string(&full).unwrap()));
            }
        }
    }
    let mut out = serde_json::Map::new();
    walk(folder, folder, &mut out);
    Value::Object(out)
}

struct Agents(Arc<World>);

#[async_trait]
impl AgentService for Agents {
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(vec![json!({ "id": "existing", "name": "ALPHA" })])
    }

    async fn create_agent_profile(&self, input: Value) -> Result<Value, ServiceError> {
        self.0.log.lock().unwrap().push(json!(["createAgentProfile", input]));
        if input["name"] == "Gamma" {
            return Err(ServiceError::new("Profile refused."));
        }
        let id = {
            let mut count = self.0.agents.lock().unwrap();
            *count += 1;
            format!("agent-{count}")
        };
        let workspace = self.0.root.join("workspaces").join(&id);
        std::fs::create_dir_all(workspace.join("imported")).unwrap();
        if input["name"] == "Alpha" {
            std::fs::write(workspace.join("imported").join("notes.txt"), "old notes").unwrap();
        }
        self.0.workspaces.lock().unwrap().insert(id.clone(), workspace.clone());
        Ok(json!({ "id": id, "name": input["name"], "workspacePath": workspace.to_string_lossy() }))
    }

    async fn create_routine(&self, input: Value, options: Value) -> Result<Value, ServiceError> {
        self.0.log.lock().unwrap().push(json!(["createRoutine", input, options]));
        if input["name"] == "No zone" {
            return Err(ServiceError::new("Routine refused."));
        }
        Ok(Value::Null)
    }

    async fn create_memory(&self, input: Value) -> Result<Value, ServiceError> {
        self.0.log.lock().unwrap().push(json!(["createMemory", input]));
        Ok(Value::Null)
    }

    async fn memory_limit(&self) -> Result<u32, ServiceError> {
        Ok(3)
    }

    async fn initialize_memory_selection(&self, agent_id: &str) -> Result<(), ServiceError> {
        self.0.log.lock().unwrap().push(json!(["initializeMemorySelection", agent_id]));
        Ok(())
    }

    async fn set_avatar(&self, agent_id: &str, image: Option<AvatarImage>) -> Result<Value, ServiceError> {
        let shown = image.map(|image| json!([image.mime_type, image.bytes.len()]));
        self.0.log.lock().unwrap().push(json!(["setAvatar", agent_id, shown]));
        Ok(json!({ "id": agent_id, "avatar": true }))
    }

    async fn delete_agent(&self, agent_id: &str) -> Result<(), ServiceError> {
        self.0.log.lock().unwrap().push(json!(["deleteAgent", agent_id]));
        Ok(())
    }

    async fn channel_command(&self, command: Value, actor: Value) -> Result<Value, ServiceError> {
        let name = command["draft"]["name"].clone();
        self.0.log.lock().unwrap().push(json!(["channelCommand", command, actor]));
        Ok(json!({ "id": "channel-1", "name": name }))
    }

    async fn create_channel_memory(&self, input: Value) -> Result<Value, ServiceError> {
        self.0.log.lock().unwrap().push(json!(["createChannelMemory", input]));
        Ok(Value::Null)
    }

    async fn create_channel_routine(&self, input: Value) -> Result<Value, ServiceError> {
        self.0.log.lock().unwrap().push(json!(["createChannelRoutine", input]));
        if input["name"] == "bad" {
            return Err(ServiceError::new("Channel routine refused."));
        }
        Ok(Value::Null)
    }

    async fn delete_channel(&self, channel_id: &str) -> Result<(), ServiceError> {
        self.0.log.lock().unwrap().push(json!(["deleteChannel", channel_id]));
        Ok(())
    }
}

struct Skills(Arc<World>);

#[async_trait]
impl SkillService for Skills {
    async fn install_local(&self, agent_id: &str, skill_id: &str, revision: u64) -> Result<Value, ServiceError> {
        let input = json!({ "agentId": agent_id, "skillId": skill_id, "revision": revision });
        self.0.log.lock().unwrap().push(json!(["installLocal", input]));
        Ok(Value::Null)
    }

    async fn library_list(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.0.library.lock().unwrap().clone())
    }

    async fn library_create(&self, agent_id: &str, source_path: &str) -> Result<Value, ServiceError> {
        let mut folder = self.0.workspaces.lock().unwrap()[agent_id].clone();
        for part in source_path.split('/') {
            folder.push(part);
        }
        self.0.log.lock().unwrap().push(json!(["libraryCreate", agent_id, source_path, tree(&folder)]));
        let slug = source_path.rsplit('/').next().unwrap().to_owned();
        if slug == "fail" {
            return Err(ServiceError::new("Library refused."));
        }
        let mut library = self.0.library.lock().unwrap();
        let item = json!({ "id": format!("skill-{}", library.len() + 1), "slug": slug, "name": slug, "version": 1 });
        library.push(item.clone());
        Ok(item)
    }

    async fn library_revise(
        &self,
        agent_id: &str,
        id: &str,
        expected_revision: u64,
        source_path: &str,
    ) -> Result<Value, ServiceError> {
        self.0.log.lock().unwrap().push(json!(["libraryRevise", agent_id, id, expected_revision, source_path]));
        Ok(json!({ "id": id, "version": expected_revision + 1 }))
    }

    async fn library_withdraw(&self, id: &str, revision: u64) -> Result<(), ServiceError> {
        self.0.log.lock().unwrap().push(json!(["libraryWithdraw", id, revision]));
        Ok(())
    }
}

struct Host;

#[async_trait]
impl HostService for Host {
    async fn channel_actor(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "id": "owner", "name": "You" }))
    }
}

fn normalize(value: &Value, root: &Path) -> Value {
    let text = serde_json::to_string(value).unwrap().replace(&*root.to_string_lossy(), "<root>");
    let uuid = regex::Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap();
    serde_json::from_str(&uuid.replace_all(&text, "uuid")).unwrap()
}

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agent-import.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The import over fake agents and a fake library, with the exports of the fixture as files.
fn import_in(root: &Path, fixture: &Value) -> (Arc<World>, AgentImportService) {
    let user_data = root.join("data");
    std::fs::create_dir_all(&user_data).unwrap();
    std::fs::write(
        user_data.join("codebot-server-timezone-v1.json"),
        r#"{"version":1,"timezone":"Europe/Berlin"}"#,
    )
    .unwrap();
    for (name, bytes) in fixture["zips"].as_object().unwrap() {
        let bytes = base64::engine::general_purpose::STANDARD.decode(bytes.as_str().unwrap()).unwrap();
        std::fs::write(root.join(format!("{name}.zip")), bytes).unwrap();
    }
    let world = Arc::new(World {
        root: root.to_owned(),
        log: Arc::default(),
        agents: Mutex::new(0),
        workspaces: Mutex::default(),
        library: Mutex::default(),
    });
    let services = AppServices::not_ready();
    services.install_agents(Arc::new(Agents(Arc::clone(&world))));
    services.install_skills(Arc::new(Skills(Arc::clone(&world))));
    services.install_host(Arc::new(Host));
    (world, AgentImportService::new(services, user_data))
}

/// A person of another computer: the export comes over the network, its file goes away with the import, and the result
/// has the name and the time zone of the person. A person who is not an admin changes no skill of this computer.
#[tokio::test]
async fn a_person_of_another_computer_imports_in_their_own_name() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path();
    let (world, service) = import_in(root, &fixture());
    let zip = std::fs::read(root.join("main.zip")).unwrap();
    let files = || std::fs::read_dir(root.join("data").join("agent-import-uploads")).map_or(0, |files| files.count());
    let whole = service.stage_whole(zip.clone(), "ann").await.unwrap();
    assert_eq!(files(), 1);

    let upload = service.open_upload(zip.len() as u64, "ann").await.unwrap();
    assert_eq!(files(), 1, "the new export takes the place of the earlier one");
    let (first, second) = zip.split_at(1_000);
    assert_eq!(service.write_upload(&upload, 0, first.to_vec(), "ann").await.unwrap(), 1_000);
    assert_eq!(service.write_upload(&upload, 1_000, second.to_vec(), "ann").await.unwrap(), zip.len() as u64);
    let preview = service.stage_parts(&upload, "ann").await.unwrap();
    assert_eq!(preview["agents"], whole["agents"]);

    let caller = |id: &str| Caller {
        id: id.to_owned(),
        name: "Ann".to_owned(),
        timezone: Some("America/Lima".to_owned()),
        revise_skills: false,
        member_id: Some(id.to_owned()),
    };
    let (token, keys, channels) = (preview["token"].as_str().unwrap(), ["alpha".to_owned()], ["team".to_owned()]);
    let closed = "The export is no longer open. Choose it again.";
    assert_eq!(service.apply(token, &keys, &channels).await.unwrap_err().message, closed);
    assert_eq!(service.apply_of(token, &keys, &channels, caller("ben")).await.unwrap_err().message, closed);
    world.library.lock().unwrap().push(json!({ "id": "skill-7", "slug": "web", "name": "Web", "version": 4 }));
    world.log.lock().unwrap().clear();
    let result = service.apply_of(token, &keys, &channels, caller("ann")).await.unwrap();
    assert_eq!((&result["agents"][0]["id"], &result["channels"][0]["name"]), (&json!("agent-1"), &json!("Team")));
    let log = world.log.lock().unwrap().clone();
    let calls = |name: &str| -> Vec<&Value> { log.iter().filter(|call| call[0] == name).collect() };
    assert_eq!(calls("createAgentProfile")[0][1]["memberId"], "ann", "the agent belongs to the member before it gets its files and routines");
    let first = |name: &str| log.iter().position(|call| call[0] == name).expect("a call");
    assert!(first("createAgentProfile") < first("createRoutine"));
    assert!(calls("createRoutine").iter().all(|call| call[2]["requesterIds"] == json!(["ann"])));
    assert_eq!(calls("channelCommand")[0][2], json!({ "id": "ann", "name": "Ann" }));
    assert_eq!(calls("createRoutine")[1][1]["timezone"], "America/Lima", "a routine without a time zone of its own");
    let kept = json!({ "agentId": "agent-1", "skillId": "skill-7", "revision": 4 });
    assert_eq!((calls("installLocal")[0][1].clone(), calls("libraryCreate").len(), calls("libraryRevise").len()), (kept, 0, 0));
    assert_eq!(files(), 0, "the file goes away with the import");
    assert_eq!(service.apply_of(token, &keys, &channels, caller("ann")).await.unwrap_err().message, closed);

    assert!(service.stage_whole(b"not a zip".to_vec(), "ann").await.is_err());
    assert_eq!(files(), 0, "an export that cannot be read leaves no file");
    let preview = service.stage_whole(zip, "ann").await.unwrap();
    service.discard(preview["token"].as_str().unwrap());
    assert_eq!(files(), 1, "only the person closes their export");
    service.discard_of(preview["token"].as_str().unwrap(), "ann");
    assert_eq!(files(), 0);
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test]
async fn the_import_answers_as_the_typescript_service() {
    let fixture = fixture();
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().to_path_buf();
    let (world, service) = import_in(&root, &fixture);

    let mut steps = Vec::new();
    let mut token = String::new();
    for expected in fixture["steps"].as_array().unwrap() {
        let name = expected["name"].as_str().unwrap();
        world.log.lock().unwrap().clear();
        let outcome = match name {
            "workspaces" => {
                let trees: serde_json::Map<String, Value> = world
                    .workspaces
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(id, path)| (id.clone(), tree(path)))
                    .collect();
                steps.push(json!({ "name": name, "result": trees }));
                continue;
            }
            "stage missing file" => service.stage(&root.join("missing.zip")).await,
            "stage main" | "stage main again" => {
                let preview = service.stage(&root.join("main.zip")).await;
                if let Ok(preview) = &preview {
                    token = preview["token"].as_str().unwrap().to_owned();
                }
                preview
            }
            "apply unknown key" => service.apply(&token, &["nope".to_owned()], &[]).await,
            "apply closed" => service.apply(&token, &["alpha".to_owned()], &[]).await,
            "apply" => {
                let keys: Vec<String> = ["alpha", "beta", "gamma", "delta"].iter().map(|key| (*key).to_owned()).collect();
                service.apply(&token, &keys, &["team".to_owned(), "solo".to_owned()]).await
            }
            stage => service.stage(&root.join(format!("{}.zip", stage.trim_start_matches("stage ")))).await,
        };
        let log = Value::Array(world.log.lock().unwrap().clone());
        let step = match outcome {
            Ok(result) => json!({ "name": name, "result": result, "log": log }),
            Err(error) => json!({ "name": name, "error": error.message, "log": log }),
        };
        steps.push(normalize(&step, &root));
    }
    for (got, expected) in steps.iter().zip(fixture["steps"].as_array().unwrap()) {
        assert_eq!(got, expected, "step {}", expected["name"]);
    }
    assert_eq!(steps.len(), fixture["steps"].as_array().unwrap().len());
}
