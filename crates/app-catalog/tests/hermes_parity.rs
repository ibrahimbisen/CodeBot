//! The Hermes import against `tests/fixtures/hermes-import.json`, which `tools/record-hermes.ts` records from the
//! TypeScript `HermesImportService` over a Hermes home in a temporary folder (the fixture's `tree`), fake agents and a
//! fake skill library: the same previews, errors, results, warnings, service calls, links file and files.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use codebot_app_catalog::import::hermes::{Choice, HermesImportService};
use codebot_app_services::{AgentService, AppServices, ServiceError, SkillService};
use serde_json::{Value, json};

#[derive(Default)]
struct State {
    log: Vec<Value>,
    created: u32,
    published: u32,
    workspaces: BTreeMap<String, PathBuf>,
    agents: Vec<Value>,
    memories: BTreeMap<String, Vec<Value>>,
    routines: BTreeMap<String, Vec<Value>>,
    mcp: Vec<Value>,
    library: Vec<Value>,
}

struct World {
    root: PathBuf,
    state: Mutex<State>,
}

impl World {
    fn push(&self, entry: Value) {
        self.state.lock().unwrap().log.push(entry);
    }

    fn folder(&self, agent_id: &str, folder: &str) -> Value {
        let mut path = self.state.lock().unwrap().workspaces[agent_id].clone();
        for part in folder.split('/') {
            path.push(part);
        }
        tree(&path)
    }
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
        Ok(self.0.state.lock().unwrap().agents.clone())
    }

    async fn list_mcp_servers(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.0.state.lock().unwrap().mcp.clone())
    }

    async fn create_agent_profile(&self, input: Value) -> Result<Value, ServiceError> {
        self.0.push(json!(["createAgentProfile", input]));
        if input["name"] == "Writer bot" {
            return Err(ServiceError::new("Profile refused."));
        }
        let mut state = self.0.state.lock().unwrap();
        state.created += 1;
        let id = format!("agent-{}", state.created);
        let workspace = self.0.root.join("workspaces").join(&id);
        std::fs::create_dir_all(&workspace).unwrap();
        state.workspaces.insert(id.clone(), workspace.clone());
        let agent = json!({
            "id": id,
            "name": input["name"],
            "description": input["description"],
            "workspacePath": workspace.to_string_lossy(),
        });
        state.agents.push(agent.clone());
        Ok(agent)
    }

    async fn update_agent(
        &self,
        input: Value,
        _initiating_agent_id: Option<&str>,
        _queue_while_busy: bool,
    ) -> Result<Value, ServiceError> {
        self.0.push(json!(["updateAgent", input]));
        let mut state = self.0.state.lock().unwrap();
        let agent = state.agents.iter_mut().find(|agent| agent["id"] == input["agentId"]).unwrap();
        agent["description"] = input["description"].clone();
        agent["updated"] = json!(true);
        Ok(agent.clone())
    }

    async fn delete_agent(&self, agent_id: &str) -> Result<(), ServiceError> {
        self.0.push(json!(["deleteAgent", agent_id]));
        Ok(())
    }

    async fn create_routine(&self, input: Value, options: Value) -> Result<Value, ServiceError> {
        let mut shown = input.clone();
        if shown["schedule"]["kind"] == "interval" {
            shown["schedule"]["anchorAt"] = json!("<now>");
        }
        self.0.push(json!(["createRoutine", shown, options]));
        if input["name"] == "Fails" {
            return Err(ServiceError::new("Routine refused."));
        }
        let agent_id = input["agentId"].as_str().unwrap().to_owned();
        self.0.state.lock().unwrap().routines.entry(agent_id).or_default().push(json!({ "name": input["name"] }));
        Ok(Value::Null)
    }

    async fn list_routines(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(self.0.state.lock().unwrap().routines.get(agent_id).cloned().unwrap_or_default())
    }

    async fn create_memory(&self, input: Value) -> Result<Value, ServiceError> {
        self.0.push(json!(["createMemory", input]));
        let agent_id = input["agentId"].as_str().unwrap().to_owned();
        self.0.state.lock().unwrap().memories.entry(agent_id).or_default().push(json!({ "text": input["text"] }));
        Ok(Value::Null)
    }

    async fn list_memories(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(self.0.state.lock().unwrap().memories.get(agent_id).cloned().unwrap_or_default())
    }

    async fn memory_limit(&self) -> Result<u32, ServiceError> {
        Ok(3)
    }

    async fn initialize_memory_selection(&self, agent_id: &str) -> Result<(), ServiceError> {
        self.0.push(json!(["initializeMemorySelection", agent_id]));
        Ok(())
    }

    async fn save_mcp_server(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
        let config = input["config"].clone();
        self.0.push(json!(["saveMcpServer", config]));
        if config["name"] == "refused" {
            return Err(ServiceError::new("Server refused."));
        }
        let mut state = self.0.state.lock().unwrap();
        state.mcp.push(json!({ "name": config["name"] }));
        Ok(state.mcp.clone())
    }
}

struct Skills(Arc<World>);

#[async_trait]
impl SkillService for Skills {
    async fn install_local(&self, agent_id: &str, skill_id: &str, revision: u64) -> Result<Value, ServiceError> {
        self.0.push(json!(["installLocal", { "agentId": agent_id, "skillId": skill_id, "revision": revision }]));
        if skill_id == "lib-new-2" {
            return Err(ServiceError::new("Install refused."));
        }
        Ok(Value::Null)
    }

    async fn library_list(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.0.state.lock().unwrap().library.clone())
    }

    async fn library_create(&self, agent_id: &str, source_path: &str) -> Result<Value, ServiceError> {
        let files = self.0.folder(agent_id, source_path);
        self.0.push(json!(["libraryCreate", agent_id, source_path, files]));
        let mut state = self.0.state.lock().unwrap();
        state.published += 1;
        let slug = source_path.rsplit('/').next().unwrap();
        let item = json!({ "id": format!("lib-new-{}", state.published), "slug": slug, "version": 1 });
        state.library.push(item.clone());
        Ok(item)
    }

    async fn library_revise(
        &self,
        agent_id: &str,
        id: &str,
        expected_revision: u64,
        source_path: &str,
    ) -> Result<Value, ServiceError> {
        let files = self.0.folder(agent_id, source_path);
        self.0.push(json!(["libraryRevise", agent_id, id, expected_revision, source_path, files]));
        Ok(json!({ "id": id, "version": expected_revision + 1 }))
    }

    async fn library_withdraw(&self, id: &str, revision: u64) -> Result<(), ServiceError> {
        self.0.push(json!(["libraryWithdraw", id, revision]));
        Ok(())
    }
}

fn normalize(value: &Value, root: &Path) -> Value {
    let mut text = serde_json::to_string(value).unwrap();
    // The service shows a folder under the home folder as `~/...` (`displayPath`), so a temp folder inside the home
    // folder (TMPDIR under $HOME) appears in that form too.
    let shown = codebot_app_catalog::import::hermes_reader::display_path(root);
    for form in [root.to_string_lossy().into_owned(), shown] {
        let escaped = serde_json::to_string(&form).unwrap();
        text = text.replace(escaped.trim_matches('"'), "<root>");
    }
    let uuid = regex::Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap();
    serde_json::from_str(&uuid.replace_all(&text, "uuid")).unwrap()
}

fn choices(list: &[(&str, &[&str])]) -> Vec<Choice> {
    list.iter()
        .map(|(key, allow)| Choice {
            key: (*key).to_owned(),
            allow: allow.iter().map(|item| (*item).to_owned()).collect(),
        })
        .collect()
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test]
async fn the_hermes_import_answers_as_the_typescript_service() {
    let fixture: Value = serde_json::from_str(
        &std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hermes-import.json"))
            .unwrap(),
    )
    .unwrap();
    let folder = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(folder.path()).unwrap();
    let home = root.join(".hermes");
    for (path, text) in fixture["tree"].as_object().unwrap() {
        let mut full = home.clone();
        for part in path.split('/') {
            full.push(part);
        }
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, text.as_str().unwrap()).unwrap();
    }
    let user_data = root.join("data");
    std::fs::create_dir_all(&user_data).unwrap();
    std::fs::write(user_data.join("codebot-server-timezone-v1.json"), r#"{"version":1,"timezone":"Europe/Berlin"}"#)
        .unwrap();
    let links = user_data.join("codebot-hermes-imports-v1.json");
    let world = Arc::new(World {
        root: root.clone(),
        state: Mutex::new(State {
            mcp: vec![json!({ "name": "taken" })],
            library: vec![json!({ "id": "lib-one", "slug": "one", "version": 3 })],
            ..State::default()
        }),
    });
    let services = AppServices::not_ready();
    services.install_agents(Arc::new(Agents(Arc::clone(&world))));
    services.install_skills(Arc::new(Skills(Arc::clone(&world))));
    let service = HermesImportService::new(services, user_data.clone());

    let mut token = String::new();
    let expected_steps = fixture["steps"].as_array().unwrap();
    for expected in expected_steps {
        let name = expected["name"].as_str().unwrap();
        world.state.lock().unwrap().log.clear();
        let stage = |path: PathBuf| {
            let service = &service;
            async move { service.stage(&path).await }
        };
        let outcome = match name {
            "workspaces" => {
                let workspaces = world.state.lock().unwrap().workspaces.clone();
                let files: serde_json::Map<String, Value> =
                    workspaces.iter().map(|(id, path)| (id.clone(), tree(path))).collect();
                let step = json!({ "name": name, "result": files });
                assert_eq!(normalize(&step, &root), *expected, "step {name}");
                continue;
            }
            "stage missing" => stage(root.join("missing")).await,
            "stage profile folder" => stage(home.join("profiles").join("empty")).await,
            "stage" | "stage again" | "damaged links" => {
                if name == "damaged links" {
                    std::fs::write(&links, "{ damaged").unwrap();
                }
                stage(home.clone()).await
            }
            "apply wrong token" => service.apply("nope", &[]).await,
            "apply missing profile" => service.apply(&token, &choices(&[("default", &[]), ("ghost", &[])])).await,
            "apply" => {
                let allow: &[&str] = &["skill:tool", "mcp:tracker", "mcp:remote", "mcp:Taken", "mcp:refused"];
                let list = choices(&[("default", allow), ("coder", &["mcp:tracker"]), ("writer_bot", &[])]);
                service.apply(&token, &list).await
            }
            "apply closed" | "discarded" => service.apply(&token, &[]).await,
            "links" => Ok(serde_json::from_str(&std::fs::read_to_string(&links).unwrap()).unwrap()),
            "apply again" => service.apply(&token, &choices(&[("default", &[]), ("coder", &[])])).await,
            "discard" => {
                let preview = stage(home.clone()).await.unwrap();
                token = preview["token"].as_str().unwrap().to_owned();
                service.discard("other");
                let kept = service.apply(&token, &[]).await;
                let preview = stage(home.clone()).await.unwrap();
                token = preview["token"].as_str().unwrap().to_owned();
                service.discard(&token);
                kept
            }
            other => panic!("unknown step {other}"),
        };
        if (name.starts_with("stage") || name == "damaged links")
            && let Some(found) = outcome.as_ref().ok().and_then(|preview| preview.get("token")).and_then(Value::as_str)
        {
            token = found.to_owned();
        }
        let log = Value::Array(world.state.lock().unwrap().log.clone());
        let step = match outcome {
            Ok(result) => json!({ "name": name, "result": result, "log": log }),
            Err(error) => json!({ "name": name, "error": error.message, "log": log }),
        };
        assert_eq!(normalize(&step, &root), *expected, "step {name}");
    }
}
