//! Parity with the TypeScript storage scan: `crates/core/tests/fixtures/storage-usage.json`, recorded by
//! `crates/core/tests/ts/record-storage-usage.ts` (the parsers, the remote decoders, and the real
//! `StorageUsageService` over a temp tree with a made-up database, mailbox, agents, channels and workflow files).
use super::parse;
use super::usage::{Roots, Service, Sources};
use crate::agent_groups::Failure;
use async_trait::async_trait;
use codebot_app_services::{AgentService, AppServices, ServiceError};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

fn fixture() -> Value {
    serde_json::from_str(include_str!("../../../tests/fixtures/storage-usage.json")).unwrap()
}

fn outcome<T>(result: Result<T, String>, value: impl FnOnce(T) -> Value) -> Value {
    match result {
        Ok(ok) => json!({ "ok": value(ok) }),
        Err(error) => json!({ "error": error }),
    }
}

fn with_input(input: &Value, outcome: Value) -> Value {
    let mut out = json!({ "input": input });
    out.as_object_mut().unwrap().extend(outcome.as_object().unwrap().clone());
    out
}

fn check(cases: &Value, name: &str, parse: &dyn Fn(&Value) -> Value) {
    for case in cases[name].as_array().unwrap() {
        let input = case.get("input").cloned().unwrap_or(Value::Null);
        assert_eq!(with_input(&input, parse(&input)), *case, "{name} {input}");
    }
}

#[test]
fn the_parsers_match_ts() {
    let parsers = &fixture()["parsers"];
    check(parsers, "usage", &|input| outcome(parse::parse_get_usage(input), |usage| usage.to_value()));
    check(parsers, "delete", &|input| outcome(parse::parse_delete(input), |file| json!({ "fileId": file })));
    check(parsers, "clear", &|input| outcome(parse::parse_clear(input), |category| json!({ "category": category })));
    check(parsers, "openFile", &|input| {
        outcome(parse::parse_open_file(input), |(file, action)| json!({ "fileId": file, "action": action }))
    });
}

#[test]
fn the_remote_decoders_match_ts() {
    let decoders = &fixture()["decoders"];
    // The text of a refused answer never reaches the renderer (it becomes the "unsafe data" error): only the verdict
    // and the decoded value count.
    for (name, decode) in [("usage", parse::decode_usage as fn(&Value) -> Result<Value, String>), ("channel", parse::decode_channel_usage)] {
        for case in decoders[name].as_array().unwrap() {
            match decode(&case["input"]) {
                Ok(value) => assert_eq!(case["ok"], value, "{name} {case}"),
                Err(_) => assert!(case.get("error").is_some(), "{name} {case}"),
            }
        }
    }
    for case in decoders["scope"].as_array().unwrap() {
        let text = |key: &str| case["input"][key].as_str().map(str::to_owned);
        let input = parse::UsageInput {
            scope: text("scope").unwrap(),
            agent_id: text("agentId"),
            conversation_id: None,
            channel_id: text("channelId"),
            force: None,
        };
        let got = match parse::assert_scope(case["result"].clone(), &input) {
            Ok(_) => json!({ "ok": null }),
            Err(error) => json!({ "error": error }),
        };
        assert_eq!(got.get("error"), case.get("error"), "{case}");
        assert_eq!(got.get("ok").is_some(), case.get("ok").is_some(), "{case}");
    }
}

/// The agent service the TypeScript run had: the recorded mailbox, agents, channel files and workflow files.
struct Fake {
    stored: Mutex<Vec<Value>>,
    agents: Vec<Value>,
}

#[async_trait]
impl AgentService for Fake {
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.agents.clone())
    }
    async fn list_stored_files(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.stored.lock().unwrap().clone())
    }
    async fn delete_stored_file(&self, file_id: &str) -> Result<(), ServiceError> {
        self.stored.lock().unwrap().retain(|file| file["attachment"]["id"] != file_id);
        Ok(())
    }
    async fn storage_channel_files(&self, channel_id: &str) -> Result<Option<Vec<Value>>, ServiceError> {
        Ok((channel_id == "ch1").then(|| {
            vec![json!({ "attachmentId": "att2", "messageId": "m9" }), json!({ "attachmentId": "gen2", "messageId": "m10" })]
        }))
    }
    async fn storage_workflow_files(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(vec![json!({
            "attachmentId": "gen1",
            "workflow": { "id": "wf1", "name": "Flow", "folder": { "id": "f1", "name": "Folder" } },
            "createdAt": "2026-02-01T00:00:00.000Z",
        })])
    }
}

/// `storageThreads`, `storageThreadSize` and `storagePlacementPage` over the recorded rows.
fn database(fixture: &Value) -> Arc<dyn Fn(&str, Value) -> Result<Value, Failure> + Send + Sync> {
    let (threads, sizes, placements) = (fixture["threads"].clone(), fixture["sizes"].clone(), fixture["placements"].clone());
    Arc::new(move |method, params| match method {
        "db:threads.storage.threads" => Ok(Value::Array(
            threads
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| params.get("agentId").is_none_or(|agent| *agent == row["agent_id"]))
                .map(|row| json!({ "threadId": row["thread_id"], "agentId": row["agent_id"], "title": row["title"] }))
                .collect(),
        )),
        "db:threads.storage.threadSize" => {
            let size = &sizes[params["threadId"].as_str().unwrap()];
            Ok(if size.is_null() { json!({ "messageCount": 0, "bytes": 0 }) } else { json!({ "messageCount": size["message_count"], "bytes": size["bytes"] }) })
        }
        "db:threads.storage.placementPage" => {
            let after = params["afterId"].as_str().unwrap();
            let limit = params["limit"].as_u64().unwrap() as usize;
            let mut rows: Vec<&Value> = placements.as_array().unwrap().iter().filter(|row| row["attachment_id"].as_str().unwrap() > after).collect();
            rows.sort_by(|a, b| a["attachment_id"].as_str().cmp(&b["attachment_id"].as_str()));
            rows.truncate(limit);
            let found: Vec<Value> = rows
                .iter()
                .filter_map(|row| {
                    let (row_id, owner) = (row["attachment_id"].as_str()?, row["owner_id"].as_str()?);
                    let at = owner.find(':').filter(|at| *at > 0)?;
                    let attachment = row_id.strip_prefix(&format!("{owner}:"))?;
                    Some(json!({ "attachmentId": attachment, "threadId": &owner[..at], "messageId": &owner[at + 1..], "createdAt": row["created_at"] }))
                })
                .collect();
            let next = (rows.len() == limit).then(|| rows.last().map(|row| row["attachment_id"].clone())).flatten();
            Ok(json!({ "placements": found, "nextId": next }))
        }
        other => Err(Failure::plain(format!("unexpected {other}"))),
    })
}

fn listing(root: &Path) -> Vec<String> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                out.push(path.strip_prefix(base).unwrap().to_string_lossy().into_owned());
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// What the recorder masks: the root, the scan time and the free bytes of the disk.
fn mask(value: &Value, root: &str) -> Value {
    fn walk(value: &mut Value, root: &str) {
        match value {
            Value::String(text) => *text = text.replace(root, "$ROOT"),
            Value::Array(items) => items.iter_mut().for_each(|item| walk(item, root)),
            Value::Object(fields) => {
                for (key, item) in fields.iter_mut() {
                    if key == "scannedAt" {
                        *item = json!("$NOW");
                    } else if key == "freeBytes" {
                        *item = json!("$FREE");
                    } else {
                        walk(item, root);
                    }
                }
            }
            _ => {}
        }
    }
    let mut masked = value.clone();
    walk(&mut masked, root);
    masked
}

fn unmask(value: &Value, root: &str) -> Value {
    serde_json::from_str(&value.to_string().replace("$ROOT", root)).unwrap()
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test]
async fn a_new_file_is_in_the_list_at_once() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let root_text = root.to_string_lossy().into_owned();
    let recorded = fixture();
    let mut stored = unmask(&recorded["stored"], &root_text).as_array().unwrap().clone();
    let new = stored.pop().unwrap();
    let agents = unmask(&recorded["agents"], &root_text).as_array().unwrap().clone();
    let fake = Arc::new(Fake { stored: Mutex::new(stored), agents });
    let services = AppServices::not_ready();
    services.install_agents(Arc::<Fake>::clone(&fake));
    let roots = Roots {
        database: root.join("codebot.db"),
        downloads: root.join("downloads"),
        caches: Vec::new(),
        logs: Vec::new(),
        runtimes: None,
        data: root.clone(),
    };
    let service = Service::new(Sources { roots, db: database(&recorded), services }, std::collections::HashSet::new);
    let input = parse::parse_get_usage(&json!({ "scope": "host" })).unwrap();
    let names = |usage: &Value| -> Vec<Value> { usage["files"].as_array().unwrap().iter().map(|file| file["id"].clone()).collect() };
    let first = service.usage(&input).await.unwrap();
    assert!(!names(&first).contains(&new["attachment"]["id"]), "{first}");
    assert_eq!(service.usage(&input).await.unwrap()["scannedAt"], first["scannedAt"]);
    fake.stored.lock().unwrap().push(new.clone());
    assert!(names(&service.usage(&input).await.unwrap()).contains(&new["attachment"]["id"]));
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test]
async fn the_scan_delete_and_clear_match_ts() {
    let recorded = fixture();
    // The tests make their folders under the OBC data folder through `TMPDIR` (`tools/env.sh`).
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let root_text = root.to_string_lossy().into_owned();
    for (path, size) in recorded["tree"].as_object().unwrap() {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, vec![1u8; size.as_u64().unwrap() as usize]).unwrap();
    }
    let stored = unmask(&recorded["stored"], &root_text);
    let agents = unmask(&recorded["agents"], &root_text);
    let fake = Arc::new(Fake { stored: Mutex::new(stored.as_array().unwrap().clone()), agents: agents.as_array().unwrap().clone() });
    let services = AppServices::not_ready();
    services.install_agents(fake);
    let at = |path: &str| -> PathBuf { root.join(path) };
    let roots = Roots {
        database: at("data/codebot.db"),
        downloads: at("downloads"),
        caches: ["remote-attachments", "remote-shared-files", "remote-workspace-files"].iter().map(|n| at("data").join(n)).collect(),
        logs: ["remote", "update", "providers", "agents", "main"].iter().map(|n| at("data/logs").join(n)).collect(),
        runtimes: Some(at("runtimes")),
        data: at("data"),
    };
    let library: std::collections::HashSet<String> = ["gen2", "att2"].iter().map(|id| (*id).to_owned()).collect();
    let service = Service::new(Sources { roots, db: database(&recorded), services }, move || library.clone());
    for step in recorded["steps"].as_array().unwrap() {
        let input = &step["input"];
        let result: Result<Value, Failure> = match step["call"].as_str().unwrap() {
            "usage" => service.usage(&parse::parse_get_usage(input).unwrap()).await,
            "delete" => service.delete_file(input["fileId"].as_str().unwrap()).await.map(|()| Value::Null),
            _ => service.clear(input["category"].as_str().unwrap()).await.map(|()| Value::Null),
        };
        let mut got = json!({ "call": step["call"], "input": input });
        match result {
            Ok(value) => got["ok"] = mask(&value, &root_text),
            Err(failure) => got["error"] = json!(failure.message),
        }
        if step.get("after").is_some() {
            got["after"] = json!(listing(&root));
        }
        assert_eq!(got, *step, "{input}");
    }
}
