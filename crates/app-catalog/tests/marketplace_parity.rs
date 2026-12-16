//! The marketplace agent and agent template channels against `tests/fixtures/marketplace.json`, which
//! `tools/record-marketplace.ts` records from the TypeScript `AgentMarketplaceService` and `AgentTemplateService` (with
//! the payload parsers of their handlers) over a fake account service, fake agents and a fake skill library: the same
//! payloads, results, errors, requests (with their form fields), service calls and files. The steps marked `child`
//! run as a local server child: the marketplace reads and the template catalog go through the desktop app's relay
//! (`ParentApp`), the template publications through the account.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use codebot_app_services::account::resolve_url;
use codebot_app_services::{
    AgentService, AppServices, AuthRequest, AvatarImage, CentralAuth, FormValue, ParentApp, ServiceError, SkillService,
};
use serde_json::{Value, json};

type Log = Arc<Mutex<Vec<Value>>>;

struct World {
    root: PathBuf,
    api: String,
    data: Value,
    responses: Value,
    log: Log,
    created: Mutex<u32>,
    routines: Mutex<u32>,
    published: Mutex<u32>,
    workspaces: Mutex<BTreeMap<String, PathBuf>>,
}

impl World {
    fn push(&self, entry: Value) {
        self.log.lock().unwrap().push(entry);
    }

    fn folder(&self, agent_id: &str, folder: &str) -> Value {
        let mut path = self.workspaces.lock().unwrap()[agent_id].clone();
        for part in folder.split('/') {
            path.push(part);
        }
        tree(&path)
    }

    fn list(&self, key: &str, agent_id: &str) -> Option<Vec<Value>> {
        self.data[key].get(agent_id).and_then(Value::as_array).cloned()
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

fn failed(message: &str) -> ServiceError {
    ServiceError::new(message)
}

/// The request body as the recorder logs it: the form fields (the snapshot parsed), the JSON body, or null.
fn shown_body(init: &AuthRequest) -> Value {
    match (&init.form, &init.body) {
        (Some(fields), _) => {
            let fields: Vec<Value> = fields
                .iter()
                .map(|field| match &field.value {
                    FormValue::Text(text) if field.name == "snapshot" => {
                        json!([field.name, serde_json::from_str::<Value>(text).unwrap()])
                    }
                    FormValue::Text(text) => json!([field.name, text]),
                    FormValue::File { bytes, mime_type, file_name } => {
                        json!([field.name, { "type": mime_type, "fileName": file_name, "size": bytes.len() }])
                    }
                })
                .collect();
            json!({ "form": fields })
        }
        (None, Some(text)) => json!({ "json": serde_json::from_str::<Value>(text).unwrap() }),
        (None, None) => Value::Null,
    }
}

impl World {
    fn answer(&self, method: &str, path: &str) -> Result<Value, ServiceError> {
        let key = format!("{method} {path}");
        match self.responses.get(&key) {
            Some(answer) if answer.get("fail").is_some() => Err(failed(answer["fail"].as_str().unwrap())),
            Some(answer) => Ok(answer["json"].clone()),
            None => Err(failed(&format!("Unexpected {key}"))),
        }
    }

    fn download(&self, path: &str) -> Result<Vec<u8>, ServiceError> {
        let key = format!("GET {}", path.replace(&self.api, ""));
        match self.responses.get(&key).and_then(|answer| answer.get("bytes")).and_then(Value::as_str) {
            Some(bytes) => Ok(STANDARD.decode(bytes).unwrap()),
            None => Err(failed(&format!("Unexpected download {path}"))),
        }
    }
}

/// `LocalServerMarketplace`: the desktop app's relay of a local server child.
struct Relay(Arc<World>);

#[async_trait]
impl ParentApp for Relay {
    async fn request_authorized(&self, path: &str, init: AuthRequest) -> Result<Value, ServiceError> {
        self.0.push(json!(["relay-request", init.method, path, shown_body(&init)]));
        self.0.answer(&init.method, path)
    }

    async fn download_authorized(&self, path: &str) -> Result<Vec<u8>, ServiceError> {
        self.0.push(json!(["relay-download", path]));
        self.0.download(path)
    }
}

struct Account(Arc<World>);

#[async_trait]
impl CentralAuth for Account {
    async fn resolve_api_url(&self, path: &str) -> Result<String, ServiceError> {
        resolve_url(&self.0.api, path)
    }

    async fn request_authorized(
        &self,
        path: &str,
        init: AuthRequest,
        timeout_ms: Option<u64>,
    ) -> Result<Value, ServiceError> {
        self.0.push(json!(["request", init.method, path, shown_body(&init), timeout_ms]));
        self.0.answer(&init.method, path)
    }

    async fn download_authorized(&self, path: &str, _timeout_ms: Option<u64>) -> Result<Vec<u8>, ServiceError> {
        self.0.push(json!(["download", path]));
        self.0.download(path)
    }
}

struct Agents(Arc<World>);

#[async_trait]
impl AgentService for Agents {
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.0.data["agents"].as_array().unwrap().clone())
    }

    async fn list_routines(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(self.0.list("routines", agent_id).unwrap_or_default())
    }

    async fn resolve_avatar(&self, agent_id: &str) -> Option<Value> {
        self.0.data["avatars"].get(agent_id).cloned()
    }

    async fn create_agent_profile(&self, input: Value) -> Result<Value, ServiceError> {
        self.0.push(json!(["createAgentProfile", input]));
        let id = {
            let mut created = self.0.created.lock().unwrap();
            *created += 1;
            format!("new-{created}")
        };
        let workspace = self.0.root.join("workspaces").join(&id);
        std::fs::create_dir_all(&workspace).unwrap();
        self.0.workspaces.lock().unwrap().insert(id.clone(), workspace.clone());
        Ok(json!({ "id": id, "name": input["name"], "workspacePath": workspace.to_string_lossy() }))
    }

    async fn update_agent(
        &self,
        input: Value,
        _initiating_agent_id: Option<&str>,
        _queue_while_busy: bool,
    ) -> Result<Value, ServiceError> {
        self.0.push(json!(["updateAgent", input]));
        Ok(json!({ "id": input["agentId"], "updated": true }))
    }

    async fn set_avatar(&self, agent_id: &str, image: Option<AvatarImage>) -> Result<Value, ServiceError> {
        let shown = image.as_ref().map(|image| json!([image.mime_type, STANDARD.encode(&image.bytes)]));
        self.0.push(json!(["setAvatar", agent_id, shown]));
        Ok(json!({ "id": agent_id, "avatar": image.is_some() }))
    }

    async fn create_routine(&self, input: Value, options: Value) -> Result<Value, ServiceError> {
        let mut shown = input.clone();
        if shown["schedule"]["kind"] == "interval" {
            shown["schedule"]["anchorAt"] = json!("<now>");
        }
        self.0.push(json!(["createRoutine", shown, options]));
        if input["name"] == "Boom" {
            return Err(failed("Routine refused."));
        }
        let mut count = self.0.routines.lock().unwrap();
        *count += 1;
        Ok(json!({ "id": format!("routine-{count}") }))
    }

    async fn delete_routine(&self, input: Value, options: Value) -> Result<(), ServiceError> {
        self.0.push(json!(["deleteRoutine", input, options]));
        Ok(())
    }

    async fn set_marketplace_source(&self, agent_id: &str, source: Value) -> Result<Value, ServiceError> {
        self.0.push(json!(["setMarketplaceSource", agent_id, source]));
        Ok(json!({ "id": agent_id, "marketplaceSource": source }))
    }

    async fn delete_agent(&self, agent_id: &str) -> Result<(), ServiceError> {
        self.0.push(json!(["deleteAgent", agent_id]));
        Ok(())
    }
}

struct Skills(Arc<World>);

#[async_trait]
impl SkillService for Skills {
    async fn list_installed(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(self.0.list("installed", agent_id).unwrap_or_default())
    }

    async fn list_publishable(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        self.0.list("publishable", agent_id).ok_or_else(|| failed("Skills are not readable."))
    }

    async fn list_template_skills(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        self.0.list("templateSkills", agent_id).ok_or_else(|| failed("Template skills failed."))
    }

    async fn install_version(&self, agent_id: &str, skill_id: &str, version_id: &str, _accept_update: bool) -> Result<Value, ServiceError> {
        self.0.push(json!(["installVersion", { "agentId": agent_id, "skillId": skill_id, "versionId": version_id }]));
        if skill_id == "s-fail" {
            return Err(failed("Skill install failed."));
        }
        Ok(Value::Null)
    }

    async fn uninstall(&self, agent_id: &str, skill_id: &str) -> Result<(), ServiceError> {
        self.0.push(json!(["uninstall", { "agentId": agent_id, "skillId": skill_id }]));
        Ok(())
    }

    async fn install_local(&self, agent_id: &str, skill_id: &str, revision: u64) -> Result<Value, ServiceError> {
        self.0.push(json!(["installLocal", { "agentId": agent_id, "skillId": skill_id, "revision": revision }]));
        Ok(Value::Null)
    }

    async fn library_list(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.0.data["library"].as_array().unwrap().clone())
    }

    async fn library_bundle(&self, id: &str, revision: u64) -> Result<Vec<u8>, ServiceError> {
        self.0.push(json!(["libraryBundle", id, revision]));
        Ok(STANDARD.decode(self.0.data["bundles"][format!("{id}:{revision}")].as_str().unwrap()).unwrap())
    }

    async fn library_create(&self, agent_id: &str, source_path: &str) -> Result<Value, ServiceError> {
        self.0.push(json!(["libraryCreate", agent_id, source_path, self.0.folder(agent_id, source_path)]));
        if source_path.ends_with("/fail") {
            return Err(failed("Library refused."));
        }
        let mut published = self.0.published.lock().unwrap();
        *published += 1;
        Ok(json!({ "id": format!("lib-new-{published}"), "version": 1 }))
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
    serde_json::from_str(&serde_json::to_string(value).unwrap().replace(&*root.to_string_lossy(), "<root>")).unwrap()
}

#[tokio::test]
async fn the_channels_answer_as_the_typescript_services() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().to_path_buf();
    let source =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/marketplace.json")).unwrap();
    let escaped = serde_json::to_string(&*root.to_string_lossy()).unwrap();
    let fixture: Value = serde_json::from_str(&source.replace("<root>", escaped.trim_matches('"'))).unwrap();
    let responses = fixture["responses"].clone();
    let avatar = STANDARD.decode(responses["GET /media/l1.png"]["bytes"].as_str().unwrap()).unwrap();
    std::fs::write(root.join("avatar.png"), avatar).unwrap();
    let mut workspaces = BTreeMap::new();
    for agent in fixture["world"]["agents"].as_array().unwrap() {
        let path = PathBuf::from(agent["workspacePath"].as_str().unwrap());
        std::fs::create_dir_all(&path).unwrap();
        workspaces.insert(agent["id"].as_str().unwrap().to_owned(), path);
    }
    let world = Arc::new(World {
        root: root.clone(),
        api: fixture["api"].as_str().unwrap().to_owned(),
        data: fixture["world"].clone(),
        responses,
        log: Arc::default(),
        created: Mutex::new(0),
        routines: Mutex::new(0),
        published: Mutex::new(0),
        workspaces: Mutex::new(workspaces),
    });
    let services = AppServices::not_ready();
    services.install_account(Arc::new(Account(Arc::clone(&world))));
    services.install_agents(Arc::new(Agents(Arc::clone(&world))));
    services.install_skills(Arc::new(Skills(Arc::clone(&world))));

    let expected_steps = fixture["steps"].as_array().unwrap();
    let mut count = 0;
    for expected in expected_steps {
        let channel = expected["channel"].as_str().unwrap();
        let child = expected.get("child").is_some();
        if child && services.parent().is_none() {
            services.install_parent(Arc::new(Relay(Arc::clone(&world))));
        }
        if channel == "workspaces" {
            let mut left = serde_json::Map::new();
            for (agent_id, path) in world.workspaces.lock().unwrap().iter() {
                let files = tree(path);
                if files.as_object().is_some_and(|files| !files.is_empty()) {
                    left.insert(agent_id.clone(), files);
                }
            }
            assert_eq!(normalize(&Value::Object(left), &root), expected["result"], "files left in the workspaces");
            count += 1;
            continue;
        }
        world.log.lock().unwrap().clear();
        let payload = expected["payload"].clone();
        let outcome = if channel.starts_with("marketplace-agents:") {
            codebot_app_catalog::marketplace::call(&services, channel, payload.clone()).await
        } else {
            codebot_app_catalog::templates::call(&services, channel, payload.clone()).await
        };
        let log = Value::Array(world.log.lock().unwrap().clone());
        let mut step = match outcome {
            Ok(result) => json!({ "channel": channel, "payload": payload, "result": result, "log": log }),
            Err(error) => json!({ "channel": channel, "payload": payload, "error": error.message, "log": log }),
        };
        if child {
            step["child"] = json!(true);
        }
        assert_eq!(normalize(&step, &root), normalize(expected, &root), "{channel} {payload}");
        count += 1;
    }
    assert_eq!(count, expected_steps.len());
}
