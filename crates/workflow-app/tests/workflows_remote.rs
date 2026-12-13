//! The other-server branch of the `workflows` channels against fake servers (workflow-handlers.ts `remote`,
//! `remoteFolders`, `serviceCatalog`, `exportFile`), and the file export on this computer: capability checks, routes,
//! bodies, decoders, and that the file is written only where the save dialog says.
use async_trait::async_trait;
use codebot_app_services::{AgentService, AppServices, RemoteRequestInit, RemoteServers, ServiceError, ShellEffects};
use codebot_db::endpoints::MainDb;
use codebot_workflow_app::db::Database;
use codebot_workflow_app::workflows::file_export::ExportSide;
use codebot_workflow_app::workflows::{self, Workflows, WorkflowsConfig, remote};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A fake server: its capabilities, the answer of each path, and every request it got.
#[derive(Default)]
struct Servers {
    capabilities: Vec<&'static str>,
    answers: Vec<(&'static str, Value)>,
    seen: Mutex<Vec<Value>>,
}

#[async_trait]
impl RemoteServers for Servers {
    async fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
        server_id == "team" && self.capabilities.contains(&capability)
    }

    async fn request(&self, server_id: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
        self.seen.lock().unwrap().push(json!({ "server": server_id, "path": path, "method": init.method, "body": init.body }));
        if server_id != "team" {
            return Err(ServiceError::server_not_found());
        }
        Ok(self.answers.iter().find(|(known, _)| *known == path).map_or(Value::Null, |(_, answer)| answer.clone()))
    }

    async fn download_attachment(&self, attachment_id: &str, server_id: &str, _: Value) -> Result<Value, ServiceError> {
        self.seen.lock().unwrap().push(json!({ "server": server_id, "download": attachment_id }));
        match attachment_id {
            "remote-file" => Ok(json!({ "bytes": "aGk=", "name": "a.txt", "mimeType": "text/plain" })),
            _ => Err(ServiceError::server_not_found()),
        }
    }
}

/// The save dialog: answers `chosen` (none: canceled) and keeps the options it was opened with.
struct Shell {
    chosen: Option<PathBuf>,
    downloads: PathBuf,
    opened: Mutex<Vec<Value>>,
}

#[async_trait]
impl ShellEffects for Shell {
    async fn show_save_dialog(&self, options: Value) -> Result<Value, ServiceError> {
        self.opened.lock().unwrap().push(options);
        Ok(match &self.chosen {
            Some(path) => json!({ "canceled": false, "filePath": path }),
            None => json!({ "canceled": true }),
        })
    }

    fn downloads_folder(&self) -> Option<PathBuf> {
        Some(self.downloads.clone())
    }
}

/// The agents and the mailbox's attachments.
struct Agents {
    file: PathBuf,
}

#[async_trait]
impl AgentService for Agents {
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(vec![json!({ "id": "agent-1", "name": "Ada", "title": "" })])
    }

    async fn resolve_attachment(&self, attachment_id: &str) -> Result<Option<Value>, ServiceError> {
        Ok((attachment_id == "file-a")
            .then(|| json!({ "path": self.file, "name": "note.txt", "mimeType": "text/plain" })))
    }
}

fn params(server: &str, payload: Value) -> Value {
    json!({ "serverId": server, "payload": payload })
}

async fn call(servers: &Servers, channel: &str, payload: Value) -> Result<Value, (String, Option<String>)> {
    let (server, parsed) = workflows::route(channel, &params("team", payload.clone())).expect("a valid request");
    assert_eq!(server.as_deref(), Some("team"));
    let input = match parsed {
        workflows::Parsed::Id(id) => Value::String(id),
        workflows::Parsed::Input(input) => input,
        workflows::Parsed::None => Value::Null,
        workflows::Parsed::Folder(_) => payload,
    };
    remote::call(servers, "team", channel, input).await.map_err(|failure| (failure.message, failure.reference))
}

#[tokio::test]
async fn the_local_server_stays_here_and_others_go_to_their_server() {
    let (server, _) = workflows::route("workflows:list", &params("local", Value::Null)).unwrap();
    assert_eq!(server, None);
    let (server, parsed) = workflows::route("workflows:get", &params("team", json!("w1"))).unwrap();
    assert_eq!((server.as_deref(), parsed), (Some("team"), workflows::Parsed::Id("w1".into())));
    assert!(workflows::route("workflows:get", &json!("x")).is_err());
    assert!(remote::REMOTE.iter().all(|channel| workflows::METHODS.contains(channel)));
    assert_eq!(remote::REMOTE.len(), workflows::METHODS.len());
}

#[tokio::test]
async fn an_old_server_is_refused_before_any_request() {
    let servers = Servers::default();
    let failure = call(&servers, "workflows:delete", json!("w1")).await.unwrap_err();
    assert_eq!(failure.0, "This server does not support workflows. Update CodeBot on the computer that runs it.");
    // `remoteFolders`: its own text.
    let servers_v1 = Servers { capabilities: vec![remote::WORKFLOWS_CAPABILITY], ..Servers::default() };
    let folders = call(&servers_v1, "workflows:folders", Value::Null).await.unwrap_err();
    assert_eq!(folders.0, "Workflow folders are not supported by this connection.");
    assert!(servers.seen.lock().unwrap().is_empty());
    assert!(servers_v1.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn requests_go_to_the_route_of_the_channel_with_its_body() {
    let servers = Servers { capabilities: vec![remote::WORKFLOWS_CAPABILITY], ..Servers::default() };
    assert_eq!(call(&servers, "workflows:delete", json!("w1")).await, Ok(Value::Null));
    assert_eq!(call(&servers, "workflows:stop-run", json!("r1")).await, Ok(Value::Null));
    // `paused` is sent only to a server with `workflows-pause-v1`.
    let _ = call(&servers, "workflows:create", json!({ "title": "A", "paused": true })).await;
    let seen = servers.seen.lock().unwrap().clone();
    assert_eq!(seen[0], json!({ "server": "team", "path": "/v1/workflows/delete", "method": "POST", "body": { "workflowId": "w1" } }));
    assert_eq!(seen[1]["path"], "/v1/workflows/stop-run");
    assert_eq!(seen[1]["body"], json!({ "runId": "r1" }));
    assert_eq!(seen[2]["path"], "/v1/workflows/create");
    assert_eq!(seen[2]["body"].get("paused"), None);
}

#[tokio::test]
async fn an_answer_that_fails_its_decoder_is_unsafe_data() {
    let servers = Servers {
        capabilities: vec![remote::WORKFLOWS_CAPABILITY],
        answers: vec![("/v1/workflows/get", json!({ "nope": true }))],
        ..Servers::default()
    };
    let failure = call(&servers, "workflows:get", json!("w1")).await.unwrap_err();
    assert_eq!(failure.1.as_deref(), Some("code/protocol_error"));
}

#[tokio::test]
async fn optional_services_answer_without_a_request_on_an_old_server() {
    let servers = Servers::default();
    assert_eq!(call(&servers, "workflows:media-catalog", Value::Null).await, Ok(json!({ "models": [] })));
    assert_eq!(call(&servers, "workflows:media-providers", Value::Null).await.unwrap()["accounts"], Value::Null);
    assert!(servers.seen.lock().unwrap().is_empty());
}

fn make(root: &Path, services: &AppServices) -> Arc<Workflows> {
    let db = Arc::new(MainDb::new(Some(root.join("user-data"))));
    db.call("db:init", &json!({ "userData": root.join("user-data"), "appVersion": "0.80.0" })).expect("db:init");
    let workflows = Workflows::new(WorkflowsConfig {
        db: Database::new(db, root.join("user-data"), Some("0.80.0".to_owned())),
        services: services.clone(),
        emit: Arc::new(|_, _| {}),
    });
    workflows.set_timezone(Arc::new(|| "UTC".to_owned()));
    workflows
}

fn temp() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().expect("a temporary folder");
    let root = std::fs::canonicalize(temp.path()).expect("the real folder");
    std::fs::create_dir_all(root.join("user-data")).expect("the data folder");
    (temp, root)
}

fn side(secret: &'static str) -> ExportSide {
    ExportSide { app_version: "0.80.0".into(), has_secret: Arc::new(move |text| !secret.is_empty() && text.contains(secret)) }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_remote_export_is_saved_only_where_the_dialog_says() {
    let (_temp, root) = temp();
    let text = json!({ "format": "codebot.workflow", "version": 1, "title": "Team flow", "assets": { "file-1": { "name": "a.txt", "type": "text/plain", "data": "" } } });
    let servers = Arc::new(Servers {
        capabilities: vec![remote::WORKFLOWS_CAPABILITY, remote::WORKFLOWS_PORTABLE_CAPABILITY],
        answers: vec![(
            "/v1/workflows/export",
            json!({ "text": text.to_string(), "assets": [{ "key": "file-1", "fileId": "remote-file", "node": "n", "step": "asset" }], "problem": null }),
        )],
        ..Servers::default()
    });
    let target = root.join("chosen.json");
    let shell = Arc::new(Shell { chosen: Some(target.clone()), downloads: root.join("Downloads"), opened: Mutex::default() });
    let services = AppServices::not_ready();
    services.install_servers(Arc::clone(&servers) as Arc<dyn RemoteServers>);
    services.install_shell(Arc::clone(&shell) as Arc<dyn ShellEffects>);
    let workflows = make(&root, &services);
    let saved = workflows.export_remote_file("team", "w1".into()).await.expect("saved");
    assert_eq!(saved, json!({ "saved": true, "problem": null }));
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
    assert_eq!(written["assets"]["file-1"]["data"], "aGk=");
    let opened = shell.opened.lock().unwrap().clone();
    assert_eq!(opened[0]["title"], "Save the workflow file");
    assert_eq!(
        opened[0]["defaultPath"],
        json!(root.join("Downloads").join("Team flow.codebot-workflow.json").to_string_lossy())
    );
    assert_eq!(opened[0]["filters"], json!([{ "name": "CodeBot workflow files", "extensions": ["json"] }]));
    let seen = servers.seen.lock().unwrap().clone();
    assert_eq!(seen[0]["path"], "/v1/workflows/export");
    assert_eq!(seen[0]["body"], json!({ "workflowId": "w1" }));
    assert_eq!(seen[1], json!({ "server": "team", "download": "remote-file" }));

    // No portable capability: refused before any request.
    let old = Arc::new(Servers { capabilities: vec![remote::WORKFLOWS_CAPABILITY], ..Servers::default() });
    services.install_servers(Arc::clone(&old) as Arc<dyn RemoteServers>);
    assert!(workflows.export_remote_file("team", "w1".into()).await.is_err());
    assert!(old.seen.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_export_checks_secrets_and_writes_nothing_when_canceled() {
    let (_temp, root) = temp();
    let file = root.join("note.txt");
    std::fs::write(&file, b"hello").unwrap();
    let canceled = Arc::new(Shell { chosen: None, downloads: root.clone(), opened: Mutex::default() });
    let services = AppServices::not_ready();
    services.install_agents(Arc::new(Agents { file: file.clone() }));
    services.install_shell(Arc::clone(&canceled) as Arc<dyn ShellEffects>);
    let workflows = make(&root, &services);
    let graph = json!({
        "nodes": [
            { "id": "s", "kind": "asset", "at": { "x": 0, "y": 0 }, "fields": { "fileId": "file-a" } },
            { "id": "p", "kind": "prompt", "at": { "x": 1, "y": 0 }, "fields": { "text": "token sk-secret" } },
        ],
        "edges": [],
        "strokes": [],
    });
    let created = workflows.create(json!({ "title": "Mine", "graph": graph })).await.expect("created");
    let id = created["summary"]["id"].as_str().expect("an id").to_owned();

    // Not bound: refused (no file leaves without the secret check).
    assert!(workflows.export_file(id.clone()).await.is_err());

    workflows.set_export_side(side("sk-secret"));
    let secret = workflows.export_file(id.clone()).await.expect("an answer");
    assert_eq!(secret["saved"], false);
    assert_eq!(secret["problem"]["kind"], "secret");
    assert_eq!(secret["problem"]["fields"], json!([{ "node": "p", "step": "prompt", "field": "text" }]));
    assert!(canceled.opened.lock().unwrap().is_empty());

    workflows.set_export_side(side(""));
    assert_eq!(workflows.export_file(id.clone()).await.unwrap(), json!({ "saved": false, "problem": null }));
    assert_eq!(canceled.opened.lock().unwrap().len(), 1);
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2, "only user-data and note.txt");

    let target = root.join("out.json");
    services.install_shell(Arc::new(Shell { chosen: Some(target.clone()), downloads: root.clone(), opened: Mutex::default() }));
    assert_eq!(workflows.export_file(id).await.unwrap(), json!({ "saved": true, "problem": null }));
    let written = std::fs::read_to_string(&target).unwrap();
    assert!(written.ends_with("\n"));
    let written: Value = serde_json::from_str(&written).unwrap();
    assert_eq!(written["title"], "Mine");
    assert_eq!(written["assets"]["file-1"], json!({ "name": "note.txt", "type": "text/plain", "data": "aGVsbG8=" }));
    assert_eq!(written["graph"]["nodes"][0]["fields"]["fileId"], "file-1");
}
