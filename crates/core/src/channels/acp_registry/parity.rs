//! Parity with the TypeScript `acpRegistry`: `crates/core/tests/fixtures/client-b-acp-registry.json`, recorded by
//! `crates/core/tests/ts/record-acp-registry.ts` (the parsers, the catalog decoder and the real `AcpRegistry` over a
//! temp folder with a made-up catalog, prepare, custom agents and runtime removal; nothing is downloaded or installed).
use super::catalog::{self, decode_catalog};
use super::service::{AcpRegistry, Agents, Boxed, Options, Prepared, parse_registry_id, parse_registry_install, parse_registry_query};
use codebot_services::custom_agents::SaveInput;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The input of the recorded `AcpRegistry.install` call (it was given without `parseRegistryInstall`: a reserved id
/// reaches the registry and is refused there).
fn raw_install(value: &Value) -> super::service::InstallInput {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    super::service::InstallInput {
        registry_id: text("registryId").unwrap(),
        custom_agent_id: text("customAgentId").unwrap(),
        name: text("name"),
        distribution: text("distribution"),
    }
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("../../../tests/fixtures/client-b-acp-registry.json")).unwrap()
}

fn outcome(result: Result<Value, String>) -> Value {
    match result {
        Ok(value) => json!({ "ok": value }),
        Err(error) => json!({ "error": error }),
    }
}

fn with_input(input: &Value, outcome: Value) -> Value {
    let mut out = json!({ "input": input });
    out.as_object_mut().unwrap().extend(outcome.as_object().unwrap().clone());
    out
}

#[test]
fn the_parsers_match_ts() {
    let parsers = &fixture()["parsers"];
    let check = |name: &str, parse: &dyn Fn(&Value) -> Result<Value, String>| {
        for case in parsers[name].as_array().unwrap() {
            let input = case.get("input").cloned().unwrap_or(Value::Null);
            assert_eq!(with_input(&input, outcome(parse(&input))), *case, "{name} {input}");
        }
    };
    check("id", &|input| parse_registry_id(input).map(Value::String));
    check("query", &|input| parse_registry_query(input).map(Value::String));
    check("install", &|input| parse_registry_install(input).map(|input| input.to_json()));
}

async fn answer_once(status: u16, body: &'static str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/registry.json", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else { return };
        let mut buffer = [0u8; 4096];
        let _ = socket.read(&mut buffer).await;
        let response = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        let _ = socket.write_all(response.as_bytes()).await;
    });
    address
}

#[tokio::test]
async fn the_catalog_decodes_like_ts() {
    for case in fixture()["catalogs"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let actual = match name {
            // An answer that ends at an http address, or that is not OK: the local mock is http.
            "not https in the end" => outcome(
                catalog::download(&codebot_provider_admin::http::HttpClient::new(None), &answer_once(200, "{\"agents\":[]}").await, 1024)
                    .await
                    .map(|_| Value::Null),
            ),
            "http error" => outcome(
                catalog::download(&codebot_provider_admin::http::HttpClient::new(None), &answer_once(503, "nope").await, 1024)
                    .await
                    .map(|_| Value::Null),
            ),
            _ => outcome(decode_catalog(case["body"].as_str().unwrap().as_bytes()).map(Value::Array)),
        };
        let expected = match name {
            // Electron shows its engine's `JSON.parse` text; here it is `registryInvalid` (see `catalog`).
            "not json" => json!({ "error": "The ACP registry returned invalid data." }),
            _ => {
                let mut expected = case.clone();
                let object = expected.as_object_mut().unwrap();
                for key in ["name", "body", "url", "status"] {
                    object.remove(key);
                }
                expected
            }
        };
        assert_eq!(actual, expected, "{name}");
    }
    let body = "x".repeat(2048);
    let leaked: &'static str = Box::leak(body.into_boxed_str());
    let address = answer_once(200, leaked).await;
    let client = codebot_provider_admin::http::HttpClient::new(None);
    // An http end is refused before the body is read.
    assert_eq!(catalog::download(&client, &address, 16).await.unwrap_err(), "The ACP registry is not available. Try again.");
}

#[test]
fn the_target_uses_node_names() {
    let target = catalog::registry_target();
    assert!(!target.starts_with("macos"), "{target}");
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        assert_eq!(target, "darwin-aarch64");
    }
}

// ---- the registry ------------------------------------------------------------------------------------------------

/// `normalize` of the recorder: the temp folder is `{root}`, each generation `{gN}` in order of first sight.
#[derive(Default)]
struct Names {
    root: String,
    generations: Vec<String>,
}

impl Names {
    fn text(&mut self, text: &str) -> String {
        let mut text = text.replace(&self.root, "{root}");
        let found: Vec<String> = uuid_like(&text);
        for generation in found {
            if !self.generations.contains(&generation) {
                self.generations.push(generation.clone());
            }
            let index = self.generations.iter().position(|known| *known == generation).unwrap() + 1;
            text = text.replace(&generation, &format!("{{g{index}}}"));
        }
        text
    }

    fn value(&mut self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(text)),
            Value::Array(items) => Value::Array(items.iter().map(|item| self.value(item)).collect()),
            Value::Object(map) => Value::Object(map.iter().map(|(key, item)| (key.clone(), self.value(item))).collect()),
            other => other.clone(),
        }
    }
}

fn uuid_like(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut index = 0;
    while index + 36 <= bytes.len() {
        let candidate = &text[index..index + 36];
        let shape = candidate.bytes().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => matches!(byte, b'a'..=b'f' | b'0'..=b'9'),
        });
        if shape {
            found.push(candidate.to_owned());
            index += 36;
        } else {
            index += 1;
        }
    }
    found
}

#[derive(Default)]
struct World {
    agents: Vec<Value>,
    calls: Vec<String>,
    save_failure: Option<String>,
    catalog_fails: bool,
    names: Names,
}

type Shared = Arc<Mutex<World>>;

struct FakeAgents(Shared);

fn save_json(input: &SaveInput) -> String {
    let env: Vec<String> = input
        .env
        .iter()
        .map(|entry| format!("{{\"name\":{},\"value\":{}}}", json!(entry.name), json!(entry.value)))
        .collect();
    format!(
        "{{\"id\":{},\"name\":{},\"command\":{},\"args\":{},\"env\":[{}],\"usagePrompt\":{}}}",
        json!(input.id),
        json!(input.name),
        json!(input.command),
        json!(input.args),
        env.join(","),
        json!(input.usage_prompt)
    )
}

fn result(world: &World) -> Value {
    json!({ "agents": world.agents, "restart": "not-running" })
}

impl Agents for FakeAgents {
    fn list(&self) -> Boxed<Vec<Value>> {
        let agents = self.0.lock().unwrap().agents.clone();
        Box::pin(async move { agents })
    }

    fn save_if_unchanged(&self, input: SaveInput, expected: Option<Value>) -> Boxed<Result<Value, String>> {
        let shared = Arc::clone(&self.0);
        Box::pin(async move {
            let mut world = shared.lock().unwrap();
            let line = format!("save {} expected={}", save_json(&input), expected.as_ref().map_or("null".to_owned(), |old| old["command"].as_str().unwrap().to_owned()));
            let line = world.names.text(&line);
            world.calls.push(line);
            if world.save_failure.as_deref() == Some("before") {
                world.save_failure = None;
                return Err("The custom agent could not be saved.".to_owned());
            }
            let current = world.agents.iter().find(|agent| agent["id"] == input.id.as_str()).cloned();
            let changed = current.is_none() != expected.is_none()
                || matches!((&current, &expected), (Some(current), Some(expected))
                    if current["command"] != expected["command"] || current["args"] != expected["args"]);
            if changed {
                return Err("The custom agent changed during installation. Try again.".to_owned());
            }
            let next = json!({
                "id": input.id,
                "name": input.name,
                "command": input.command,
                "args": input.args,
                "envNames": input.env.iter().map(|entry| entry.name.clone()).collect::<Vec<_>>(),
                "usagePrompt": input.usage_prompt,
            });
            match world.agents.iter_mut().find(|agent| agent["id"] == input.id.as_str()) {
                Some(agent) => *agent = next,
                None => world.agents.push(next),
            }
            if world.save_failure.as_deref() == Some("after") {
                world.save_failure = None;
                return Err("The agent runtime did not restart.".to_owned());
            }
            Ok(result(&world))
        })
    }

    fn remove(&self, id: String) -> Boxed<Result<Value, String>> {
        let shared = Arc::clone(&self.0);
        Box::pin(async move {
            let mut world = shared.lock().unwrap();
            world.calls.push(format!("remove {id}"));
            world.agents.retain(|agent| agent["id"] != id.as_str());
            Ok(result(&world))
        })
    }
}

fn registry(root: &Path, world: &Shared, entries: Vec<Value>) -> Arc<AcpRegistry> {
    let (catalog_world, prepare_world, removal_world) = (Arc::clone(world), Arc::clone(world), Arc::clone(world));
    AcpRegistry::new(Options {
        directory: root.to_path_buf(),
        agents: Arc::new(FakeAgents(Arc::clone(world))),
        catalog: Arc::new(move || {
            let fails = catalog_world.lock().unwrap().catalog_fails;
            let entries = entries.clone();
            Box::pin(async move { if fails { Err("The ACP registry is not available. Try again.".to_owned()) } else { Ok(entries) } })
        }),
        prepare: Arc::new(move |entry, distribution, folder: PathBuf, cancel| {
            let world = Arc::clone(&prepare_world);
            Box::pin(async move {
                {
                    let mut world = world.lock().unwrap();
                    let line = world.names.text(&format!("prepare {} {distribution} {}", entry["id"].as_str().unwrap(), folder.display()));
                    world.calls.push(line);
                }
                let id = entry["id"].as_str().unwrap().to_owned();
                if id == "gamma" {
                    return Err("uv failed: token gamma-secret-value, short abc, uv-err".to_owned());
                }
                if id == "delta" {
                    cancel.cancelled().await;
                    return Err("stopped".to_owned());
                }
                let target = if distribution == "binary" {
                    entry["distribution"]["binary"]["darwin-aarch64"].clone()
                } else {
                    entry["distribution"][&distribution].clone()
                };
                std::fs::create_dir_all(folder.join("runtime")).unwrap();
                let command = folder.join("runtime").join(&id);
                std::fs::write(&command, "#!/bin/sh\n").unwrap();
                Ok(Prepared {
                    command: command.to_string_lossy().into_owned(),
                    args: target["args"].as_array().map_or_else(Vec::new, |args| args.iter().map(|arg| arg.as_str().unwrap().to_owned()).collect()),
                    env: target["env"].as_object().map_or_else(Vec::new, |env| {
                        env.iter().map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned())).collect()
                    }),
                })
            })
        }),
        runtime_removal: Arc::new(move |ids, operation| {
            removal_world.lock().unwrap().calls.push(format!("runtime removal {}", serde_json::to_string(&ids).unwrap()));
            operation
        }),
        target: "darwin-aarch64".to_owned(),
    })
}

fn records_of(root: &Path, names: &mut Names) -> Value {
    match std::fs::read_to_string(root.join("acp-registry/installed.json")) {
        Ok(text) => names.value(&serde_json::from_str(&text).unwrap()),
        Err(_) => Value::Null,
    }
}

fn versions_of(root: &Path, names: &mut Names) -> Value {
    let mut folders: Vec<String> = std::fs::read_dir(root.join("acp-registry/versions"))
        .map(|entries| entries.filter_map(|entry| entry.ok().map(|entry| entry.file_name().to_string_lossy().into_owned())).collect())
        .unwrap_or_default();
    // Random generation ids: the placeholders ({g1}, {g2}, in the order the ids first appear) are sorted, as recorded.
    folders.sort();
    let mut mapped: Vec<String> = folders.iter().map(|folder| names.text(folder)).collect();
    mapped.sort();
    json!(mapped)
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_registry_installs_like_ts() {
    let fixture = fixture();
    let folder = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(folder.path()).unwrap();
    let world: Shared = Arc::default();
    world.lock().unwrap().names.root = root.to_string_lossy().into_owned();
    let registry = registry(&root, &world, fixture["entries"].as_array().unwrap().clone());
    let mut pending: Option<tokio::task::JoinHandle<Result<Value, String>>> = None;
    for (index, expected) in fixture["steps"].as_array().unwrap().iter().enumerate() {
        world.lock().unwrap().calls.clear();
        let mut result: Option<Value> = None;
        match expected["do"].as_str().unwrap() {
            "search" => result = Some(outcome(registry.search(expected["query"].as_str().unwrap()).await)),
            "installed" => result = Some(outcome(registry.list_installed().await)),
            "status" => result = Some(outcome(Ok(registry.status()))),
            "install" => {
                let input = raw_install(&expected["input"]);
                result = Some(outcome(registry.install(input).await));
            }
            "slowInstall" => {
                let input = raw_install(&expected["input"]);
                let running = Arc::clone(&registry);
                pending = Some(tokio::spawn(async move { running.install(input).await }));
                let started = async {
                    while !world.lock().unwrap().calls.iter().any(|call| call.starts_with("prepare delta")) {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                };
                tokio::time::timeout(Duration::from_secs(10), started).await.unwrap();
            }
            "awaitSlow" => result = Some(outcome(pending.take().unwrap().await.unwrap())),
            "cancel" => {
                registry.cancel(expected["registryId"].as_str().unwrap());
                // Electron's cancel returns once the abort is sent; the install ends in its own time. Wait for the
                // version folder to go, as the recorder's next read found it gone.
                if expected["registryId"] == "delta" {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                result = Some(json!({ "ok": null }));
            }
            "remove" => result = Some(outcome(registry.uninstall(expected["registryId"].as_str().unwrap()).await.map(|()| Value::Null))),
            "agent" => world.lock().unwrap().agents.push(expected["agent"].clone()),
            "saveFailure" => world.lock().unwrap().save_failure = expected["when"].as_str().map(str::to_owned),
            "catalogFails" => world.lock().unwrap().catalog_fails = true,
            "badRecords" => std::fs::write(root.join("acp-registry/installed.json"), r#"[{"registryId":"x"}]"#).unwrap(),
            other => panic!("unknown step {other}"),
        }
        let mut world = world.lock().unwrap();
        let mut actual = expected.as_object().unwrap().clone();
        actual.remove("result");
        if let Some(result) = result {
            actual.insert("result".into(), world.names.value(&result));
        }
        actual.insert("calls".into(), json!(world.calls));
        let mut names = std::mem::take(&mut world.names);
        actual.insert("records".into(), records_of(&root, &mut names));
        actual.insert("versions".into(), versions_of(&root, &mut names));
        let agents = json!(world.agents);
        actual.insert("agents".into(), names.value(&agents));
        world.names = names;
        // The folder names are random ids, so the recording lists them in the order of its own ids: compare as a set.
        let mut expected = expected.clone();
        if let Some(list) = expected.get_mut("versions").and_then(Value::as_array_mut) {
            list.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        }
        assert_eq!(Value::Object(actual), expected, "step {index} {}", expected["do"]);
    }
    registry.close().await;
}

#[tokio::test]
async fn close_cancels_and_waits_for_the_installs() {
    let folder = tempfile::tempdir().unwrap();
    let world: Shared = Arc::default();
    let entries = fixture()["entries"].as_array().unwrap().clone();
    let registry = registry(folder.path(), &world, entries);
    let running = Arc::clone(&registry);
    let install = tokio::spawn(async move {
        running.install(parse_registry_install(&json!({ "registryId": "delta", "customAgentId": "delta" })).unwrap()).await
    });
    while registry.status().as_array().unwrap().is_empty() || world.lock().unwrap().calls.is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::timeout(Duration::from_secs(10), registry.close()).await.unwrap();
    assert_eq!(registry.status(), json!([]));
    assert_eq!(install.await.unwrap().unwrap_err(), "The agent installation was cancelled.");
}

#[test]
fn prepare_paths_and_uv_names_follow_ts() {
    use super::prepare::{registry_relative_path, uv_requirement};
    assert_eq!(registry_relative_path("./bin/agent").unwrap(), "bin/agent");
    assert_eq!(registry_relative_path("agent").unwrap(), "agent");
    for bad in ["", "./", "/abs", "C:agent", "a\\b", "a//b", "a/./b", "a/../b", "..", "a\0b"] {
        assert_eq!(registry_relative_path(bad).unwrap_err(), codebot_provider_admin::texts::text("error.provider.nativeArchiveInvalid"), "{bad:?}");
    }
    assert_eq!(uv_requirement("beta@2.1.0"), "beta==2.1.0");
    assert_eq!(uv_requirement("beta@v2.1.0"), "beta==v2.1.0");
    assert_eq!(uv_requirement("gamma==0.1.0"), "gamma==0.1.0");
    assert_eq!(uv_requirement("@s/x@1.0.0"), "@s/x==1.0.0");
}
