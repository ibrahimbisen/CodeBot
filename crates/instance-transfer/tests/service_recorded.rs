//! The service over the history, channels, webhook routines and shared skills, against a TS recording
//! (`tools/transfer-service-fixtures.ts`): the TS `InstanceTransferService` exported a seeded fake app and applied the
//! file on another fake app that logged every call. The fake apps here serve the same seed (read from the fixture);
//! the files of the export and the calls of the apply must be the same. The data folder is a temp folder.
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base64::Engine;
use codebot_app_catalog::agent_text::source_text;
use codebot_app_catalog::import::archive::{read_archive, read_entries};
use codebot_app_services::{AgentService, AppServices, AvatarImage, HostService, ServiceError, SkillService};
use codebot_instance_transfer::extras::{ServerIdentity, ServerIdentityPort, TransferExtras};
use codebot_instance_transfer::parts::{
    ChannelStorePort, SharedSkill, SharedSkillList, SharedSkillsPort, TransferParts, WebhookRoutinesPort,
};
use codebot_instance_transfer::service::{InstanceTransfer, InstanceTransferOptions, archive_limits};
use serde_json::{Map, Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/transfer-service.json")).unwrap()
}

fn rejected(message: &str) -> ServiceError {
    ServiceError::new(message)
}

/// The data folder of the seed: the files of the fixture under a temp folder.
fn data_folder(root: &Path, seed: &Value) {
    for (name, body) in seed["files"].as_object().unwrap() {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body.as_str().unwrap()).unwrap();
    }
    std::fs::create_dir_all(root.join("alpha")).unwrap();
    std::fs::create_dir_all(root.join("beta")).unwrap();
    std::fs::create_dir_all(root.join("shared")).unwrap();
}

fn listed(map: &Value, key: &str) -> Vec<Value> {
    map[key].as_array().cloned().unwrap_or_default()
}

// ---- the app that exports

struct ExportAgents {
    root: PathBuf,
    seed: Value,
}

#[async_trait]
impl AgentService for ExportAgents {
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self
            .seed["agents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|agent| {
                let mut agent = agent.clone();
                agent["workspacePath"] = json!(self.root.join(agent["id"].as_str().unwrap()).to_string_lossy());
                agent
            })
            .collect())
    }
    async fn list_routines(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(listed(&self.seed["routines"], agent_id))
    }
    async fn list_routine_runs(&self, input: Value, _: bool) -> Result<Vec<Value>, ServiceError> {
        Ok(listed(&self.seed["runs"], input["routineId"].as_str().unwrap()))
    }
    async fn list_memories(&self, _: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }
    async fn get_memory_selection(&self, _: &str) -> Result<Value, ServiceError> {
        Ok(json!({ "selections": [] }))
    }
    async fn signed_in_providers(&self) -> Result<Vec<String>, ServiceError> {
        Ok(vec!["claude".to_owned()])
    }
    async fn read_transfer_history(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(listed(&self.seed["history"], agent_id))
    }
    async fn resolve_transfer_file(&self, id: &str) -> Result<Option<Value>, ServiceError> {
        Ok(self.seed["fileInfo"].get(id).map(|info| {
            let mut info = info.clone();
            info["path"] = json!(self.root.join(info["path"].as_str().unwrap()).to_string_lossy());
            info
        }))
    }
    async fn channel_ids(&self) -> Result<Vec<String>, ServiceError> {
        Ok(self.seed["channels"].as_object().unwrap().keys().cloned().collect())
    }
    async fn get_channel(&self, id: &str) -> Result<Value, ServiceError> {
        Ok(self.seed["channels"][id].clone())
    }
    async fn resolve_channel_image(&self, id: &str) -> Option<Value> {
        self.seed["channelImages"].get(id).map(|image| {
            let mut image = image.clone();
            image["path"] = json!(self.root.join(image["path"].as_str().unwrap()).to_string_lossy());
            image
        })
    }
    async fn list_channel_memories(&self, id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(listed(&self.seed["channelMemories"], id))
    }
    async fn list_channel_routines(&self, id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(listed(&self.seed["channelRoutines"], id))
    }
    async fn list_channel_routine_runs(&self, input: Value, _: bool) -> Result<Vec<Value>, ServiceError> {
        Ok(listed(&self.seed["runs"], input["routineId"].as_str().unwrap()))
    }
    async fn sidebar_layout(&self) -> Result<Value, ServiceError> {
        Ok(self.seed["sidebar"].clone())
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
}

/// The identity port of the exporting app (`name` "Server one", no logo) and of the importing app (it logs `save`).
struct Identity(Option<Log>);

#[async_trait]
impl ServerIdentityPort for Identity {
    fn read(&self) -> Option<ServerIdentity> {
        self.0.is_none().then(|| ServerIdentity { name: "Server one".to_owned(), logo: None })
    }
    async fn save(&self, input: Value) -> codebot_instance_transfer::ports::Outcome<Value> {
        self.0.as_ref().unwrap().note("serverIdentity.save", input);
        Ok(Value::Null)
    }
}

struct Messages(Value);

#[async_trait]
impl ChannelStorePort for Messages {
    async fn messages(&self, id: &str, _: Option<u64>) -> Result<Vec<Value>, ServiceError> {
        Ok(listed(&self.0["channelMessages"], id))
    }
    async fn context_thread(&self, _: &str, _: &str) -> Result<String, ServiceError> {
        Err(rejected("unused"))
    }
    async fn stage_generated_copy(&self, _: Value) -> Result<Value, ServiceError> {
        Err(rejected("unused"))
    }
    async fn persist_messages(&self, _: &str, _: &[String], _: Vec<Value>) -> Result<(), ServiceError> {
        Err(rejected("unused"))
    }
    async fn discard_staged(&self, _: &[String]) {}
}

fn decode(text: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(text).unwrap()
}

struct Skills {
    seed: Value,
    fail_list: bool,
    log: Option<Log>,
}

#[async_trait]
impl SharedSkillsPort for Skills {
    async fn list(&self) -> Result<SharedSkillList, ServiceError> {
        if self.fail_list {
            return Err(rejected("no library"));
        }
        let list = &self.seed["skills"];
        let skills = match &self.log {
            // The importing app has one skill of the same slug as a file skill, with other files.
            Some(_) => vec![SharedSkill { id: "x1".into(), slug: "free".into(), name: "Free".into(), version: 1 }],
            None => list["list"]
                .as_array()
                .unwrap()
                .iter()
                .map(|skill| SharedSkill {
                    id: skill["id"].as_str().unwrap().into(),
                    slug: skill["slug"].as_str().unwrap().into(),
                    name: skill["name"].as_str().unwrap().into(),
                    version: skill["version"].as_u64().unwrap(),
                })
                .collect(),
        };
        let unreadable = if self.log.is_some() { Vec::new() } else { vec!["s9".to_owned()] };
        Ok(SharedSkillList { skills, unreadable })
    }
    async fn assigned(&self, _: &[String]) -> Result<HashSet<String>, ServiceError> {
        Ok(self.seed["skills"]["assigned"].as_array().unwrap().iter().map(|id| id.as_str().unwrap().to_owned()).collect())
    }
    async fn bundle(&self, id: &str, _: u64) -> Result<Vec<u8>, ServiceError> {
        if self.log.is_some() {
            return Ok(files_zip(&[("SKILL.md", "---\nname: Free\ndescription: other\n---\nchanged")]));
        }
        match self.seed["skills"]["bundles"].get(id) {
            Some(bundle) => Ok(decode(bundle.as_str().unwrap())),
            None => Err(rejected("no bundle")),
        }
    }
    async fn add(&self, bytes: Vec<u8>) -> Result<(), ServiceError> {
        let log = self.log.as_ref().unwrap();
        let files = codebot_catalog::skills::read_skill_archive(&bytes).unwrap().files;
        let args: Map<String, Value> =
            files.into_iter().map(|(name, data)| (name, json!(String::from_utf8(data).unwrap()))).collect();
        log.note("sharedSkills.add", Value::Object(args));
        Ok(())
    }
}

fn files_zip(files: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = codebot_instance_transfer::zip::ZipStream::new(Vec::new(), Box::new(codebot_instance_transfer::zip::local_now_ms));
    for (name, body) in files {
        zip.add(name, body.as_bytes(), None).unwrap();
    }
    zip.finish().unwrap()
}

struct Hooks {
    seed: Value,
    log: Option<Log>,
    fail: Option<String>,
}

#[async_trait]
impl WebhookRoutinesPort for Hooks {
    async fn list(&self, owner: Value) -> Result<Vec<Value>, ServiceError> {
        let key = format!("{}:{}", owner["kind"].as_str().unwrap(), owner["id"].as_str().unwrap());
        Ok(listed(&self.seed["webhooks"], &key))
    }
    async fn save(&self, input: Value) -> Result<Value, ServiceError> {
        let log = self.log.as_ref().unwrap();
        log.note("webhooks.save", input.clone());
        if self.fail.as_deref() == input["name"].as_str() {
            return Err(rejected("The routine was refused."));
        }
        Ok(json!({ "routine": { "id": log.next("nwh") } }))
    }
}

struct ExportHost;

#[async_trait]
impl HostService for ExportHost {
    async fn channel_actor(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "id": "owner-1", "name": "Olive" }))
    }
}

struct Plain;
#[async_trait]
impl SkillService for Plain {}

fn bytes_of(archive: &codebot_app_catalog::import::archive::Archive) -> Vec<(String, Vec<u8>)> {
    let names: Vec<String> = archive.entries().iter().map(|entry| entry.name.clone()).collect();
    let mut read = read_entries(archive, names.iter().map(String::as_str), u64::MAX).unwrap();
    names.into_iter().map(|name| { let data = read.remove(&name).unwrap(); (name, data) }).collect()
}

fn without_time(mut manifest: Value) -> Value {
    manifest["source"]["exportedAt"] = Value::Null;
    manifest
}

#[tokio::test]
async fn exports_match_the_ts_service() {
    let recorded = fixture();
    for case in recorded["exports"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let folder = tempfile::tempdir().unwrap();
        data_folder(folder.path(), &recorded["seed"]);
        let services = AppServices::not_ready();
        services.install_agents(Arc::new(ExportAgents { root: folder.path().to_owned(), seed: recorded["seed"].clone() }));
        services.install_skills(Arc::new(Plain));
        services.install_host(Arc::new(ExportHost));
        let parts = TransferParts {
            channel_store: Some(Arc::new(Messages(recorded["seed"].clone()))),
            shared_skills: Some(Arc::new(Skills { seed: recorded["seed"].clone(), fail_list: false, log: None })),
            webhooks: Some(Arc::new(Hooks { seed: recorded["seed"].clone(), log: None, fail: None })),
            ..TransferParts::default()
        };
        let skills_fail = name == "skills-fail";
        let parts = if skills_fail {
            // The bundles cannot be read: the seed has none for this case.
            let mut seed = recorded["seed"].clone();
            seed["skills"]["bundles"] = json!({});
            TransferParts { shared_skills: Some(Arc::new(Skills { seed, fail_list: false, log: None })), ..parts }
        } else {
            parts
        };
        let service = InstanceTransfer::new(InstanceTransferOptions {
            services,
            shared_root: folder.path().join("shared"),
            upload_directory: None,
            app_version: "1.2.3".to_owned(),
        })
        .with_parts(parts)
        .with_extras(TransferExtras { server_identity: Some(Arc::new(Identity(None))), ..TransferExtras::default() });
        let prepared = service.prepare_export(&case["input"], &archive_limits()).await.unwrap();
        let target = folder.path().join(case["result"]["fileName"].as_str().unwrap());
        let result = prepared.write(&target).await.unwrap();
        let lost = source_text("error.import.transferChatFilesSkipped", &[("name", "Alpha"), ("count", "1")]);
        let mut wanted_warnings = vec![json!(lost)];
        wanted_warnings.extend(case["result"]["warnings"].as_array().unwrap().iter().cloned());
        assert_eq!(result["warnings"], json!(wanted_warnings), "{name}: warnings");
        let archive = read_archive(&target, &archive_limits()).unwrap();
        let entries = bytes_of(&archive);
        let wanted = case["entries"].as_array().unwrap();
        let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
        let wanted_names: Vec<&str> = wanted.iter().map(|entry| entry["name"].as_str().unwrap()).collect();
        assert_eq!(names, wanted_names, "{name}: the files of the export");
        for ((entry, data), expected) in entries.iter().zip(wanted) {
            if entry == "codebot-transfer.json" {
                let got: Value = serde_json::from_slice(data).unwrap();
                let want = without_time(case["manifest"].clone());
                assert_eq!(codebot_services::js::stringify_pretty(&without_time(got)), codebot_services::js::stringify_pretty(&want), "{name}: manifest");
            } else {
                assert_eq!(data, &decode(expected["data"].as_str().unwrap()), "{name}: {entry}");
            }
        }
    }
}

// ---- the app that imports: every call that matters is logged

#[derive(Clone)]
struct Log(Arc<Mutex<LogState>>);

#[derive(Default)]
struct LogState {
    calls: Vec<Value>,
    ids: BTreeMap<String, String>,
    order: usize,
    count: u32,
}

impl Log {
    fn new() -> Self {
        Log(Arc::new(Mutex::new(LogState::default())))
    }
    fn normalize(&self, value: &Value) -> Value {
        let mut state = self.0.lock().unwrap();
        fn visit(value: &Value, state: &mut LogState) -> Value {
            match value {
                Value::String(text) => {
                    let mut out = String::new();
                    let bytes = text.as_bytes();
                    let mut at = 0;
                    while at < bytes.len() {
                        if at + 36 <= bytes.len() && is_uuid(&text[at..at + 36]) {
                            let found = text[at..at + 36].to_owned();
                            let next = state.ids.len() + 1;
                            let label = state.ids.entry(found).or_insert_with(|| format!("<uuid-{next}>"));
                            out.push_str(label);
                            at += 36;
                        } else {
                            let ch = text[at..].chars().next().unwrap();
                            out.push(ch);
                            at += ch.len_utf8();
                        }
                    }
                    let scratch = out.starts_with('/') && out.rsplit('/').next().is_some_and(|last| !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()));
                    Value::String(if scratch { format!("<scratch>/{}", out.rsplit('/').next().unwrap()) } else { out })
                }
                Value::Array(items) => Value::Array(items.iter().map(|item| visit(item, state)).collect()),
                Value::Object(map) => Value::Object(map.iter().map(|(key, item)| (key.clone(), visit(item, state))).collect()),
                other => other.clone(),
            }
        }
        state.order += 1;
        visit(value, &mut state)
    }
    fn note(&self, call: &str, args: Value) {
        let args = self.normalize(&args);
        self.0.lock().unwrap().calls.push(json!({ "call": call, "args": args }));
    }
    fn next(&self, prefix: &str) -> String {
        let mut state = self.0.lock().unwrap();
        state.count += 1;
        format!("{prefix}{}", state.count)
    }
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.char_indices().all(|(at, ch)| if matches!(at, 8 | 13 | 18 | 23) { ch == '-' } else { ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase() })
}

struct ImportAgents {
    dir: PathBuf,
    log: Log,
    created: Mutex<BTreeMap<String, Value>>,
}

fn attachment(id: String, name: &str, size: u64) -> Value {
    json!({ "id": id, "name": name, "size": size, "kind": "file", "mimeType": "text/plain", "previewKind": "none", "previewUrl": null })
}

#[async_trait]
impl AgentService for ImportAgents {
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }
    async fn list_models(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(vec![json!({ "provider": "claude", "id": "claude-sonnet" })])
    }
    async fn providers_off(&self) -> Result<Vec<String>, ServiceError> {
        Ok(Vec::new())
    }
    async fn signed_in_providers(&self) -> Result<Vec<String>, ServiceError> {
        Ok(vec!["claude".to_owned()])
    }
    async fn create_agent_profile(&self, input: Value) -> Result<Value, ServiceError> {
        let id = self.log.next("new-");
        let workspace = self.dir.join(&id);
        std::fs::create_dir_all(&workspace).unwrap();
        let mut agent = input;
        agent["id"] = json!(id);
        agent["workspacePath"] = json!(workspace.to_string_lossy());
        agent["notifications"] = json!(true);
        self.created.lock().unwrap().insert(id, agent.clone());
        Ok(agent)
    }
    async fn update_agent(&self, input: Value, _: Option<&str>, _: bool) -> Result<Value, ServiceError> {
        Ok(self.created.lock().unwrap()[input["agentId"].as_str().unwrap()].clone())
    }
    async fn set_avatar(&self, id: &str, _: Option<AvatarImage>) -> Result<Value, ServiceError> {
        Ok(self.created.lock().unwrap()[id].clone())
    }
    async fn delete_agent(&self, _: &str) -> Result<(), ServiceError> {
        Ok(())
    }
    async fn create_routine(&self, input: Value, _: Value) -> Result<Value, ServiceError> {
        self.log.note("createRoutine", input);
        Ok(json!({ "id": self.log.next("nr") }))
    }
    async fn import_routine_runs(&self, agent_id: &str, routine_id: &str, runs: Vec<Value>) -> Result<Vec<String>, ServiceError> {
        self.log.note("importRoutineRuns", json!({ "agentId": agent_id, "routineId": routine_id, "runs": runs }));
        Ok(runs.iter().map(|_| self.log.next("nrun")).collect())
    }
    async fn memory_limit(&self) -> Result<u32, ServiceError> {
        Ok(10)
    }
    async fn create_memory(&self, _: Value) -> Result<Value, ServiceError> {
        Ok(json!({ "id": self.log.next("mem") }))
    }
    async fn initialize_memory_selection(&self, _: &str) -> Result<(), ServiceError> {
        Ok(())
    }
    async fn get_memory_selection(&self, _: &str) -> Result<Value, ServiceError> {
        Ok(json!({ "selections": [] }))
    }
    async fn import_transfer_history(&self, mut input: Value, reader_id: &str) -> Result<(), ServiceError> {
        if let Some(files) = input["files"].as_object_mut() {
            for file in files.values_mut() {
                let content = std::fs::read_to_string(file["path"].as_str().unwrap()).unwrap();
                file["content"] = json!(content);
            }
        }
        input["readerId"] = json!(reader_id);
        self.log.note("importTransferHistory", input);
        Ok(())
    }
    async fn channel_command(&self, command: Value, actor: Value) -> Result<Value, ServiceError> {
        let id = command["channelId"].clone();
        self.log.note("channels.command", json!({ "command": command, "actor": actor }));
        Ok(json!({ "id": id }))
    }
    async fn set_channel_image(&self, id: &str, image: Option<AvatarImage>) -> Result<Value, ServiceError> {
        self.log.note("channels.setImage", json!({ "id": id, "mimeType": image.map(|image| image.mime_type) }));
        Ok(Value::Null)
    }
    async fn create_channel_memory(&self, input: Value) -> Result<Value, ServiceError> {
        self.log.note("createChannelMemory", input);
        Ok(Value::Null)
    }
    async fn create_channel_routine(&self, input: Value) -> Result<Value, ServiceError> {
        self.log.note("createChannelRoutine", input);
        Ok(json!({ "id": self.log.next("ncr") }))
    }
    async fn import_channel_routine_runs(&self, channel_id: &str, routine_id: &str, runs: Vec<Value>) -> Result<Vec<String>, ServiceError> {
        self.log.note("importChannelRoutineRuns", json!({ "channelId": channel_id, "routineId": routine_id, "runs": runs }));
        Ok(runs.iter().map(|_| self.log.next("ncrun")).collect())
    }
    async fn delete_channel(&self, id: &str) -> Result<(), ServiceError> {
        self.log.note("deleteChannel", json!(id));
        Ok(())
    }
    async fn sidebar_layout(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "agentOrder": [], "agentAssignments": {}, "sections": [] }))
    }
    async fn mutate_sidebar_layout(&self, action: Value) -> Result<Value, ServiceError> {
        self.log.note("mutateSidebar", action);
        Ok(json!({ "agentOrder": [], "agentAssignments": {}, "sections": [{ "id": "new-sec", "name": "Team" }] }))
    }
    async fn routine_flow_links(&self, _: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }
    async fn connect_routine_flow(&self, _: Value) -> Result<Value, ServiceError> {
        Ok(Value::Null)
    }
    async fn custom_providers(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }
    async fn custom_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }
}

struct ImportStore(Log);

#[async_trait]
impl ChannelStorePort for ImportStore {
    async fn messages(&self, _: &str, limit: Option<u64>) -> Result<Vec<Value>, ServiceError> {
        Ok(if limit.is_some() { vec![json!({ "sequence": 7 })] } else { Vec::new() })
    }
    async fn context_thread(&self, channel_id: &str, agent_id: &str) -> Result<String, ServiceError> {
        Ok(format!("thread-{channel_id}-{agent_id}"))
    }
    async fn stage_generated_copy(&self, input: Value) -> Result<Value, ServiceError> {
        let mut args = input.clone();
        args["content"] = json!(std::fs::read_to_string(input["sourcePath"].as_str().unwrap()).unwrap());
        self.0.note("mailbox.stageGeneratedCopy", args);
        Ok(attachment(self.0.next("copy-"), input["name"].as_str().unwrap(), 1))
    }
    async fn persist_messages(&self, channel_id: &str, staged: &[String], messages: Vec<Value>) -> Result<(), ServiceError> {
        self.0.note("mailbox.persist", json!({ "staged": staged, "event": "attachment.history-imported" }));
        self.0.note("store.update", json!({ "channelId": channel_id, "messages": messages }));
        Ok(())
    }
    async fn discard_staged(&self, _: &[String]) {}
}

struct ImportHost;

#[async_trait]
impl HostService for ImportHost {
    async fn channel_actor(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "id": "importer-1", "name": "Imogen" }))
    }
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test]
async fn applies_match_the_ts_service() {
    let recorded = fixture();
    for case in recorded["applies"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let (source_name, _) = match name {
            "history-only" => ("history-only", 0),
            _ => ("full", 0),
        };
        let export = recorded["exports"].as_array().unwrap().iter().find(|export| export["name"] == source_name).unwrap();
        let folder = tempfile::tempdir().unwrap();
        data_folder(folder.path(), &recorded["seed"]);
        let zip = folder.path().join("in.zip");
        std::fs::write(&zip, decode(export["zip"].as_str().unwrap())).unwrap();
        let log = Log::new();
        let services = AppServices::not_ready();
        services.install_agents(Arc::new(ImportAgents { dir: folder.path().join("import"), log: log.clone(), created: Mutex::new(BTreeMap::new()) }));
        services.install_skills(Arc::new(Plain));
        services.install_host(Arc::new(ImportHost));
        let fail_list = case["options"]["failSkillsList"] == true;
        let parts = TransferParts {
            channel_store: Some(Arc::new(ImportStore(log.clone()))),
            shared_skills: Some(Arc::new(Skills { seed: recorded["seed"].clone(), fail_list, log: Some(log.clone()) })),
            webhooks: Some(Arc::new(Hooks {
                seed: recorded["seed"].clone(),
                log: Some(log.clone()),
                fail: case["options"]["failHook"].as_str().map(str::to_owned),
            })),
            ..TransferParts::default()
        };
        let service = InstanceTransfer::new(InstanceTransferOptions {
            services,
            shared_root: folder.path().join("shared"),
            upload_directory: None,
            app_version: "9.9.9".to_owned(),
        })
        .with_parts(parts)
        .with_extras(TransferExtras { server_identity: Some(Arc::new(Identity(Some(log.clone())))), ..TransferExtras::default() });
        let preview = service.stage(&zip, "local", false, archive_limits()).await.unwrap();
        assert_eq!(preview["warnings"], case["preview"]["warnings"], "{name}: stage warnings");
        let mut input = case["input"].clone();
        input["token"] = preview["token"].clone();
        let result = service.apply(&input, "local", Some("Europe/Berlin")).await.unwrap();
        assert_eq!(result["warnings"], case["result"]["warnings"], "{name}: warnings");
        assert_eq!(result["skipped"], case["result"]["skipped"], "{name}: skipped");
        let ids: Vec<&Value> = result["agents"].as_array().unwrap().iter().map(|agent| &agent["id"]).collect();
        let wanted: Vec<&Value> = case["result"]["agents"].as_array().unwrap().iter().map(|agent| &agent["id"]).collect();
        assert_eq!(ids, wanted, "{name}: agents");
        let calls = log.0.lock().unwrap().calls.clone();
        let wanted_calls = case["log"].as_array().unwrap();
        for (index, (got, want)) in calls.iter().zip(wanted_calls).enumerate() {
            assert_eq!(got, want, "{name}: call {index} ({})", want["call"]);
        }
        assert_eq!(calls.len(), wanted_calls.len(), "{name}: number of calls");
    }
}
