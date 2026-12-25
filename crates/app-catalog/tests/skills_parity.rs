//! The skill channels against `tests/fixtures/skills.json`, which `src/main/rust-bridge/app-catalog-skills.test.ts`
//! records from the TypeScript `skillIpcHandlers` on the real `SkillMarketplaceService`, `LocalSkillLibrary` and
//! `githubSkillSource`: the same results, errors (with references), account requests (with their form fields), agent
//! calls, open dialogs, GitHub requests and files. GitHub is a local HTTP server here that serves the recorded answers;
//! no request leaves the machine.
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use codebot_app_catalog::skills::github::GithubOptions;
use codebot_app_catalog::skills::{self, Skills, SkillsOptions};
use codebot_app_services::account::resolve_url;
use codebot_app_services::{AgentService, AppServices, AuthRequest, CentralAuth, FormValue, ServiceError, ShellEffects};
use regex::Regex;
use serde_json::{Map, Value, json};

type Log = Arc<Mutex<Vec<Value>>>;

struct World {
    api: String,
    agents: Vec<Value>,
    responses: Value,
    dialogs: Mutex<VecDeque<Value>>,
    log: Log,
}

impl World {
    fn push(&self, entry: Value) {
        self.log.lock().unwrap().push(entry);
    }
}

fn shown_body(init: &AuthRequest) -> Value {
    match (&init.form, &init.body) {
        (Some(fields), _) => {
            let fields: Vec<Value> = fields
                .iter()
                .map(|field| match &field.value {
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
        let key = format!("{} {path}", init.method);
        match self.0.responses.get(&key) {
            Some(answer) if answer.get("fail").is_some() => Err(ServiceError::new(answer["fail"].as_str().unwrap())),
            Some(answer) => Ok(answer.get("json").cloned().unwrap_or(Value::Null)),
            None => Err(ServiceError::new(format!("Unexpected {key}"))),
        }
    }

    async fn download_authorized(&self, path: &str, _timeout_ms: Option<u64>) -> Result<Vec<u8>, ServiceError> {
        self.0.push(json!(["download", path]));
        match self.0.responses.get(format!("GET {path}")).and_then(|answer| answer.get("bytes")).and_then(Value::as_str) {
            Some(bytes) => Ok(STANDARD.decode(bytes).unwrap()),
            None => Err(ServiceError::new(format!("Unexpected download {path}"))),
        }
    }
}

struct Agents(Arc<World>);

#[async_trait]
impl AgentService for Agents {
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(self.0.agents.clone())
    }

    async fn refresh_agent_runtime(&self, agent_id: &str) -> Result<(), ServiceError> {
        self.0.push(json!(["refreshAgentRuntime", agent_id]));
        Ok(())
    }

    fn emit_event(&self, event: Value, _member_id: Option<&str>) -> bool {
        assert_eq!(event["type"], "skills-changed");
        self.0.push(json!(["skillsChanged", event["agentId"]]));
        true
    }
}

struct Shell(Arc<World>);

#[async_trait]
impl ShellEffects for Shell {
    async fn show_open_dialog(&self, options: Value) -> Result<Value, ServiceError> {
        self.0.push(json!(["dialog", options]));
        Ok(self.0.dialogs.lock().unwrap().pop_front().unwrap_or_else(|| json!({ "canceled": true, "filePaths": [] })))
    }
}

/// The GitHub API and raw file host: `/api/...` is `https://api.github.com/...`, `/raw/...` is
/// `https://raw.githubusercontent.com/...`. Each request is logged with its GitHub address.
fn github_server(answers: Value, requests: Arc<Mutex<Vec<String>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (answers, requests) = (answers.clone(), Arc::clone(&requests));
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let target = line.split(' ').nth(1).unwrap_or_default().to_owned();
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                        break;
                    }
                }
                let url = if let Some(rest) = target.strip_prefix("/api") {
                    format!("https://api.github.com{rest}")
                } else if let Some(rest) = target.strip_prefix("/raw") {
                    format!("https://raw.githubusercontent.com{rest}")
                } else {
                    target.clone()
                };
                requests.lock().unwrap().push(url.clone());
                let (status, headers, body) = match answers.get(&url) {
                    Some(answer) => {
                        let body = match answer.get("text").and_then(Value::as_str) {
                            Some(text) => text.to_owned(),
                            None => serde_json::to_string(&answer["json"]).unwrap(),
                        };
                        let headers = answer.get("headers").and_then(Value::as_object).cloned().unwrap_or_default();
                        (answer["status"].as_u64().unwrap(), headers, body)
                    }
                    None => (404, Map::new(), "missing".to_owned()),
                };
                let mut response = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
                for (name, value) in headers {
                    response.push_str(&format!("{name}: {}\r\n", value.as_str().unwrap()));
                }
                response.push_str("\r\n");
                response.push_str(&body);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let mut rest = Vec::new();
                let _ = reader.read_to_end(&mut rest);
            });
        }
    });
    address
}

static UUID: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
    Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap()
});

/// The normalizer of the recorder: the folder, the UUIDs by first appearance, and the values that change each run.
struct Normalizer {
    root: String,
    ids: Vec<(String, String)>,
}

impl Normalizer {
    fn walk(value: &Value) -> Value {
        match value {
            Value::Array(items) => Value::Array(items.iter().map(Self::walk).collect()),
            Value::Number(number) => match number.as_f64() {
                Some(float) if number.is_f64() && float.fract() == 0.0 && float.abs() < 9e15 => json!(float as i64),
                _ => value.clone(),
            },
            Value::Object(fields) => {
                let id = fields
                    .get("id")
                    .and_then(Value::as_str)
                    .or_else(|| fields.get("skillId").and_then(Value::as_str))
                    .unwrap_or_default();
                let local = id.starts_with("local-skill-");
                let generated = local || id.starts_with("github:");
                let mut out = Map::new();
                for (key, item) in fields {
                    let shown = if key == "receiptId" {
                        json!("<receipt>")
                    } else if generated && key == "bundleSha256" {
                        json!("<sha>")
                    } else if local && key == "updatedAt" {
                        json!("<mtime>")
                    } else {
                        Self::walk(item)
                    };
                    out.insert(key.clone(), shown);
                }
                Value::Object(out)
            }
            _ => value.clone(),
        }
    }

    fn apply(&mut self, value: &Value) -> Value {
        let text = serde_json::to_string(&Self::walk(value)).unwrap().replace(&self.root, "<root>");
        let ids = &mut self.ids;
        let text = UUID.replace_all(&text, |found: &regex::Captures| {
            let found = found[0].to_owned();
            if let Some((_, placeholder)) = ids.iter().find(|(id, _)| *id == found) {
                return placeholder.clone();
            }
            let placeholder = format!("<uuid-{}>", ids.len() + 1);
            ids.push((found, placeholder.clone()));
            placeholder
        });
        serde_json::from_str(&text).unwrap()
    }

    fn payload(&self, value: &Value) -> Value {
        let mut text = serde_json::to_string(value).unwrap().replace("<root>", &self.root);
        for (found, placeholder) in &self.ids {
            text = text.replace(placeholder, found);
        }
        serde_json::from_str(&text).unwrap()
    }
}

fn files(root: &Path, normalize: &mut Normalizer) -> Value {
    fn visit(root: &Path, path: &Path, out: &mut Map<String, Value>) {
        let Ok(entries) = std::fs::read_dir(path) else { return };
        for entry in entries {
            let full = entry.unwrap().path();
            if full.is_dir() {
                visit(root, &full, out);
                continue;
            }
            let mut key = full.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if std::fs::metadata(&full).unwrap().permissions().mode() & 0o111 != 0 {
                    key.push_str(" (x)");
                }
            }
            let name = full.to_string_lossy();
            let content = std::fs::read(&full).unwrap();
            let value = if name.ends_with(".zip") {
                json!("<zip>")
            } else if name.ends_with(".json") {
                serde_json::from_slice(&content).unwrap()
            } else {
                json!(String::from_utf8_lossy(&content))
            };
            out.insert(key, value);
        }
    }
    let mut out = Map::new();
    for top in ["local-skills", "workspaces"] {
        visit(root, &root.join(top), &mut out);
    }
    let normalized = normalize.apply(&Value::Object(out));
    let sorted: BTreeMap<String, Value> =
        normalized.as_object().unwrap().iter().map(|(key, value)| (key.clone(), value.clone())).collect();
    Value::Object(sorted.into_iter().collect())
}

/// The one known difference: a folder is zipped by the `zip` crate here and by fflate in TS, so the bytes (and the
/// size) differ by a few bytes. Both are valid archives of the same files; only the size of a zipped folder is hidden.
fn hide_folder_zip_size(step: &mut Value) {
    match step {
        Value::Object(fields) => {
            if fields.get("slug").and_then(Value::as_str) == Some("folder-package") && fields.contains_key("size") {
                fields.insert("size".to_owned(), json!("<folder zip size>"));
            }
            if fields.get("fileName").and_then(Value::as_str) == Some("folder-package.zip") {
                fields.insert("size".to_owned(), json!("<folder zip size>"));
            }
            fields.values_mut().for_each(hide_folder_zip_size);
        }
        Value::Array(items) => items.iter_mut().for_each(hide_folder_zip_size),
        _ => {}
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

async fn service_call(skills: &Skills, channel: &str, payload: &Value) -> Result<Value, (String, Value)> {
    let item = |index: usize| text(&payload[index]);
    let outcome = match channel {
        "service:readGithub" => skills.read_github(&text(payload)).await,
        "service:listPublishable" => skills.list_publishable(&text(payload)).await.map(Value::Array),
        "service:listTemplateSkills" => skills.list_template_skills(&text(payload)).await.map(Value::Array),
        "service:installVersion" => skills.install_version(&item(0), &item(1), &item(2), false, false).await,
        "service:libraryWithdraw" => {
            skills.library_withdraw(&item(0), item(1).parse().unwrap()).await.map(|()| Value::Null)
        }
        _ => panic!("no service call {channel}"),
    };
    outcome.map_err(|error| (error.message, Value::Null))
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_skill_channels_answer_as_the_recorded_typescript_app() {
    let folder = tempfile::tempdir().unwrap();
    let root: PathBuf = folder.path().canonicalize().unwrap();
    let root_text = root.to_string_lossy().into_owned();
    let source =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/skills.json")).unwrap();
    let fixture: Value = serde_json::from_str(&source).unwrap();
    for (path, content) in fixture["setup"].as_object().unwrap() {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        let content = content.as_str().unwrap();
        match content.strip_prefix("base64:") {
            Some(bytes) => std::fs::write(&full, STANDARD.decode(bytes).unwrap()).unwrap(),
            None => std::fs::write(&full, content).unwrap(),
        }
    }
    let mut normalize = Normalizer { root: root_text.clone(), ids: Vec::new() };
    let agents = normalize.payload(&fixture["agents"]).as_array().unwrap().clone();
    let world = Arc::new(World {
        api: text(&fixture["api"]),
        agents,
        responses: fixture["responses"].clone(),
        dialogs: Mutex::new(VecDeque::new()),
        log: Arc::default(),
    });
    let requests: Arc<Mutex<Vec<String>>> = Arc::default();
    let server = github_server(fixture["github"].clone(), Arc::clone(&requests));
    let services = AppServices::not_ready();
    services.install_account(Arc::new(Account(Arc::clone(&world))));
    services.install_agents(Arc::new(Agents(Arc::clone(&world))));
    services.install_shell(Arc::new(Shell(Arc::clone(&world))));
    let service = Skills::new(SkillsOptions {
        services: services.clone(),
        library_root: Some(root.join("local-skills")),
        github: Some(GithubOptions { api: format!("{server}/api"), raw: format!("{server}/raw") }),
    });

    let expected_steps = fixture["steps"].as_array().unwrap();
    // Every step is compared, so one run shows all the differences.
    let mut differences = Vec::new();
    for (index, expected) in expected_steps.iter().enumerate() {
        let channel = text(&expected["channel"]);
        let payload = expected["payload"].clone();
        world.log.lock().unwrap().clear();
        requests.lock().unwrap().clear();
        if channel == "files" {
            let actual = json!({ "channel": "files", "payload": null, "result": files(&root, &mut normalize), "log": [] });
            if actual != *expected {
                differences.push(format!("the files at the end\n  rust: {actual}\n  ts:   {expected}"));
            }
            continue;
        }
        let input = normalize.payload(&payload);
        let outcome: Result<Value, (String, Value)> = match channel.as_str() {
            "write" => {
                std::fs::write(text(&input["path"]), text(&input["content"])).unwrap();
                Ok(Value::Null)
            }
            "dialog" => {
                world.dialogs.lock().unwrap().push_back(input.clone());
                Ok(Value::Null)
            }
            name if name.starts_with("service:") => service_call(&service, name, &input).await,
            _ => skills::call(&service, &channel, input.clone())
                .await
                .map_err(|error| (error.message, error.reference.map_or(Value::Null, Value::String))),
        };
        let mut log = world.log.lock().unwrap().clone();
        let mut github = requests.lock().unwrap().clone();
        github.sort();
        log.extend(github.into_iter().map(|url| json!(["github", url])));
        let mut step = Map::new();
        step.insert("channel".to_owned(), json!(channel));
        step.insert("payload".to_owned(), payload.clone());
        match outcome {
            Ok(result) => {
                step.insert("result".to_owned(), result);
            }
            Err((message, reference)) => {
                step.insert("error".to_owned(), json!(message));
                step.insert("reference".to_owned(), reference);
            }
        }
        step.insert("log".to_owned(), Value::Array(log));
        let mut actual = normalize.apply(&Value::Object(step));
        let mut expected = expected.clone();
        hide_folder_zip_size(&mut actual);
        hide_folder_zip_size(&mut expected);
        if actual != expected {
            differences.push(format!("step {index}: {channel} {payload}\n  rust: {actual}\n  ts:   {expected}"));
        }
    }
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
}
