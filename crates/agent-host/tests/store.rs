//! Replays `tests/fixtures/store-scenarios.json` (recorded from the TypeScript `AgentStore` on a real database by
//! `tools/record-store.ts`) on the Rust agent store: each step's result or error (with its reference), the new events and
//! command receipts, the stored roster (`agent_json` text byte for byte), threads, provider sessions and the files
//! under the folder. The recorder's header describes the format and the normalization.
use codebot_agent_host::contracts::legacy_agent_id;
use codebot_agent_host::error::AgentError;
use codebot_agent_host::store::agent::js_value;
use codebot_agent_host::store::{AgentStore, NewAgentInput, StoreConfig};
use codebot_db::endpoints::MainDb;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/store-scenarios.json");
    codebot_agent_host::files::js_json_parse(&std::fs::read_to_string(path).expect("fixture")).expect("fixture JSON")
}

/// The one known difference in stored text: a JS string can hold a lone UTF-16 surrogate (the preview is cut at 180
/// units, inside an emoji), which `JSON.stringify` writes as `\udXXX`; a Rust string cannot, so the Rust store keeps
/// U+FFFD there (what `JSON.parse` of the TypeScript text gives in Rust, `files::js_json_parse`). The recorded
/// `agent_json` texts are compared with that change.
fn rust_stored_text(entry: &mut Value) {
    let Some(rows) = entry.get_mut("agents").and_then(Value::as_array_mut) else { return };
    for row in rows {
        if let Some(Value::String(text)) = row.get_mut(5)
            && let Some(fixed) = codebot_db::line_json::replace_lone_surrogates(text)
        {
            *text = fixed.replace("\\uFFFD", "\u{FFFD}");
        }
    }
}

/// The other known difference: the TypeScript store did not start with an agent that it could not read. The Rust store
/// brings the agent back, so that the others can start (`damaged_data.rs`).
fn refused_a_damaged_agent(expected: &Value) -> bool {
    expected["error"]["message"].as_str().is_some_and(|text| text.contains("has an unreadable"))
}

/// The normalization of the recorder (`normalizer(root)`).
struct Normalizer {
    root: String,
    ids: HashMap<String, usize>,
    uuid: Regex,
    time: Regex,
}

impl Normalizer {
    fn new(root: &Path) -> Self {
        Self {
            root: root.display().to_string(),
            ids: HashMap::new(),
            // A UUID, also in the spaced form of a name made from an id ("Agent 298e609d F96c 46c1 9dad Ae0f89e19057").
            uuid: Regex::new(r"(?i)[0-9a-f]{8}[- ][0-9a-f]{4}[- ][0-9a-f]{4}[- ][0-9a-f]{4}[- ][0-9a-f]{12}").unwrap(),
            time: Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z").unwrap(),
        }
    }

    fn text(&mut self, value: &str) -> String {
        let rooted = value.replace(&self.root, "<root>");
        let mut out = String::new();
        let mut last = 0;
        let matches: Vec<(usize, usize, String)> =
            self.uuid.find_iter(&rooted).map(|m| (m.start(), m.end(), m.as_str().to_lowercase().replace(' ', "-"))).collect();
        for (start, end, key) in matches {
            out.push_str(&rooted[last..start]);
            let next = self.ids.len() + 1;
            let number = *self.ids.entry(key).or_insert(next);
            out.push_str(&format!("<uuid:{number}>"));
            last = end;
        }
        out.push_str(&rooted[last..]);
        self.time.replace_all(&out, "<time>").into_owned()
    }

    fn value(&mut self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(text)),
            Value::Array(items) => Value::Array(items.iter().map(|item| self.value(item)).collect()),
            Value::Object(map) => {
                let mut out = Map::new();
                for (key, item) in map {
                    let key = self.text(key);
                    let item = self.value(item);
                    out.insert(key, item);
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }
}

fn base64(text: &str) -> Vec<u8> {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits = 0u32;
    let mut count = 0;
    let mut out = Vec::new();
    for byte in text.bytes().filter(|byte| *byte != b'=') {
        let value = alphabet.iter().position(|c| *c == byte).expect("base64") as u32;
        bits = (bits << 6) | value;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    out
}

fn list_files(root: &Path) -> Vec<Value> {
    fn walk(folder: &Path, prefix: &str, root_text: &str, found: &mut Vec<Value>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            let path = folder.join(&name);
            let relative = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            if relative.starts_with("userData/codebot.db") {
                continue;
            }
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                format!("{:o}", metadata.permissions().mode() & 0o777)
            };
            #[cfg(not(unix))]
            let mode = String::from("?");
            if metadata.file_type().is_symlink() {
                found.push(json!(format!("{relative} -> {}", std::fs::read_link(&path).unwrap().display())));
            } else if metadata.is_dir() {
                // Known deviation of codebot-db (AGENT-STORE request of 2026-12-10 in integration-health.md):
                // `CodeBotDb::open_with` sets the user data folder to 0700, where TS `mkdir(.., { recursive: true,
                // mode: 0o700 })` keeps the mode of the folder that exists. This test makes the folder, so the TS
                // recording shows the test's mode.
                let mode = if relative == "userData" { String::from("755") } else { mode };
                found.push(json!(format!("{relative}/ {mode}")));
                walk(&path, &relative, root_text, found);
            } else {
                // The text is measured with the folder as `<root>`, so the size does not depend on the temporary folder.
                let bytes = std::fs::read(&path).unwrap();
                let text = (!bytes.contains(&0)).then(|| String::from_utf8_lossy(&bytes).replace(root_text, "<root>"));
                let shown = match text {
                    Some(text) if text.len() <= 400 => serde_json::to_string(&text).unwrap(),
                    Some(text) => format!("{} bytes", text.len()),
                    None => format!("{} bytes", bytes.len()),
                };
                found.push(json!(format!("{relative} {mode} {shown}")));
            }
        }
    }
    let mut found = Vec::new();
    walk(root, "", &root.display().to_string(), &mut found);
    found
}

fn error_value(error: &AgentError) -> Value {
    json!({ "message": error.message, "reference": error.reference })
}

struct Replay {
    root: PathBuf,
    user_data: PathBuf,
    home: PathBuf,
    store: Option<Arc<AgentStore>>,
    saved: HashMap<String, String>,
    norm: Normalizer,
    last_sequence: i64,
    receipts: HashSet<String>,
    previous: HashMap<&'static str, String>,
}

impl Replay {
    fn fill(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => {
                let mut text = text.replace("${root}", &self.root.display().to_string());
                for (name, id) in &self.saved {
                    text = text.replace(&format!("${{legacy:{name}}}"), &legacy_agent_id(id));
                    text = text.replace(&format!("${{{name}}}"), id);
                }
                Value::String(text)
            }
            Value::Array(items) => Value::Array(items.iter().map(|item| self.fill(item)).collect()),
            Value::Object(map) => Value::Object(map.iter().map(|(key, item)| (key.clone(), self.fill(item))).collect()),
            other => other.clone(),
        }
    }

    fn store(&self) -> &Arc<AgentStore> {
        self.store.as_ref().expect("the store is started")
    }

    fn path(&self, relative: &Value) -> PathBuf {
        self.root.join(relative.as_str().unwrap())
    }

    fn sql(&self, statement: &str) -> Result<Value, AgentError> {
        self.store()
            .database()
            .with(|db| db.connection().execute_batch(statement).map_err(Into::into))
            .map(|()| Value::Null)
    }

    async fn run(&mut self, op: &str, args: &[Value]) -> Result<Value, AgentError> {
        let text = |index: usize| args.get(index).and_then(Value::as_str);
        let agent = |agent: codebot_agent_host::store::Agent| Value::Object(agent);
        match op {
            "start" => {
                let db = Arc::new(MainDb::new(None));
                let store = Arc::new(AgentStore::new(StoreConfig {
                    user_data: self.user_data.clone(),
                    codebot_root: self.home.join("CodeBot"),
                    app_version: "0.0.0-test".into(),
                    db,
                }));
                self.store = Some(Arc::clone(&store));
                store.ready().map(|()| Value::Null)
            }
            "writeFile" => {
                let path = self.path(&args[0]);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, args[1].as_str().unwrap()).unwrap();
                Ok(Value::Null)
            }
            "mkdir" => {
                std::fs::create_dir_all(self.path(&args[0])).unwrap();
                Ok(Value::Null)
            }
            "rmdir" => {
                let _ = std::fs::remove_dir_all(self.path(&args[0]));
                Ok(Value::Null)
            }
            "rename" => {
                let to = self.path(&args[1]);
                std::fs::create_dir_all(to.parent().unwrap()).unwrap();
                std::fs::rename(self.path(&args[0]), to).unwrap();
                Ok(Value::Null)
            }
            "symlink" => {
                #[cfg(unix)]
                std::os::unix::fs::symlink(args[0].as_str().unwrap(), self.path(&args[1])).unwrap();
                Ok(Value::Null)
            }
            "sql" => self.sql(args[0].as_str().unwrap()),
            "createMany" => {
                let mut first = None;
                for index in 0..args[0].as_u64().unwrap() {
                    let input = NewAgentInput {
                        name: format!("Agent {index}"),
                        avatar_seed: json!("seed-1"),
                        avatar_hue: Some(Value::Null),
                        ..NewAgentInput::default()
                    };
                    let created = self.store().create_agent(&input, None).await?;
                    first.get_or_insert(codebot_agent_host::store::agent::id(&created).to_string());
                }
                self.saved.insert("first".into(), first.unwrap_or_default());
                Ok(json!(self.store().list().len()))
            }
            "list" => Ok(Value::Array(self.store().list().into_iter().map(agent).collect())),
            "get" => Ok(self.store().get(text(0).unwrap()).map_or(Value::Null, agent)),
            "isHidden" => Ok(json!(self.store().is_hidden(text(0).unwrap()))),
            "providerOf" => Ok(self.store().provider_of(text(0).unwrap()).map_or(Value::Null, Value::String)),
            "ownsThread" => Ok(json!(self.store().owns_thread(text(0).unwrap()))),
            "mainThreadAgentId" => Ok(self.store().main_thread_agent_id(text(0).unwrap()).map_or(Value::Null, Value::String)),
            "create" => {
                let input = args[0].as_object().unwrap();
                let new = NewAgentInput {
                    name: input.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                    description: input.get("description").and_then(Value::as_str).unwrap_or_default().to_string(),
                    avatar_seed: input.get("avatarSeed").cloned().unwrap_or(Value::Null),
                    avatar_hue: input.get("avatarHue").cloned(),
                    avatar_color: input.get("avatarColor").cloned(),
                    project_id: input.get("projectId").and_then(Value::as_str).map(str::to_string),
                };
                self.store().create_agent(&new, text(1)).await.map(agent)
            }
            "update" => self.store().update_agent(args[0].as_object().unwrap(), text(1)).map(agent),
            "setHidden" => self.store().set_hidden(text(0).unwrap(), text(1)).map(agent),
            "setMarketplaceSource" => self.store().set_marketplace_source(text(0).unwrap(), &args[1]).map(agent),
            "setSessionSettingOverrides" => {
                self.store().set_session_setting_overrides(text(0).unwrap(), &args[1], text(2)).map(agent)
            }
            "clearSessionSettingReset" => {
                self.store().clear_session_setting_reset(text(0).unwrap(), text(1).unwrap()).map(|()| Value::Null)
            }
            "setAvatar" => {
                let image = args[1].as_object().map(|image| {
                    (image["mimeType"].as_str().unwrap().to_string(), base64(image["base64"].as_str().unwrap()))
                });
                let image = image.as_ref().map(|(mime, bytes)| (mime.as_str(), bytes.as_slice()));
                self.store().set_avatar(text(0).unwrap(), image).map(agent)
            }
            "resolveAvatar" => self.store().resolve_avatar(text(0).unwrap()).map(|avatar| {
                avatar.map_or(Value::Null, |avatar| {
                    json!({ "path": avatar.path.display().to_string(), "mimeType": avatar.mime_type, "version": avatar.version })
                })
            }),
            "delete" => self.store().delete_agent(text(0).unwrap()).await.map(|found| found.map_or(Value::Null, agent)),
            "existing" => self.store().existing(text(0).unwrap()).map(agent),
            "getOrCreate" => self.store().get_or_create(text(0).unwrap(), text(1), text(2)).await.map(agent),
            "ensureThreadId" => self.store().ensure_thread_id(text(0).unwrap()).map(Value::String),
            "restoreThreadIdentity" => {
                self.store().restore_thread_identity(text(0).unwrap(), text(1), text(2)).map(|()| Value::Null)
            }
            "updatePreview" => self.store().update_preview(text(0).unwrap(), text(1).unwrap()).map(|()| Value::Null),
            "clearPreview" => self.store().clear_preview(text(0).unwrap()).map(|()| Value::Null),
            "bindProviderSession" => {
                self.store().bind_provider_session(text(0).unwrap(), text(1).unwrap(), text(2).unwrap())
            }
            "activeProviderSession" => self.store().active_provider_session(text(0).unwrap()).map(|found| found.unwrap_or(Value::Null)),
            "duplicate" => self.store().duplicate_agent(text(0).unwrap(), text(1).unwrap()).await.map(agent),
            "committedDuplication" => {
                self.store().committed_agent_duplication(text(0).unwrap(), text(1).unwrap()).map(|found| found.unwrap_or(Value::Null))
            }
            "commitDuplication" => {
                self.store().commit_agent_duplication(text(0).unwrap(), text(1).unwrap(), text(2).unwrap(), &args[3])
            }
            "saveReviewedProfile" => self.store().save_reviewed_profile(text(0).unwrap(), &args[1]).map(agent),
            "commitReviewedProfile" => {
                self.store().commit_reviewed_profile(text(0).unwrap(), &args[1], text(2).unwrap(), &args[3])
            }
            other => panic!("unknown op {other}"),
        }
    }

    /// The rows and files after a step, as the recorder keeps them.
    fn observe(&mut self, entry: &mut Map<String, Value>) {
        let Some(store) = self.store.clone() else { return };
        let last = self.last_sequence;
        type Rows = (Vec<(i64, Value)>, Vec<(String, Value)>, Vec<Value>, Vec<Value>, Vec<Value>);
        let rows: Rows = store
            .database()
            .with(|db| {
                let connection = db.connection();
                let mut statement = connection.prepare(
                    "SELECT sequence, command_id, aggregate_type, aggregate_id, event_type, payload_json FROM orchestration_events WHERE sequence > ? ORDER BY sequence",
                )?;
                let events = statement
                    .query_map([last], |row| {
                        let payload: String = row.get(5)?;
                        Ok((
                            row.get::<_, i64>(0)?,
                            json!([
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                                row.get::<_, String>(4)?,
                                js_value(serde_json::from_str(&payload).unwrap())
                            ]),
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut statement =
                    connection.prepare("SELECT command_id, result_json FROM orchestration_command_receipts ORDER BY first_sequence, command_id")?;
                let receipts = statement
                    .query_map([], |row| {
                        let result: String = row.get(1)?;
                        Ok((row.get::<_, String>(0)?, js_value(serde_json::from_str(&result).unwrap())))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut statement = connection.prepare(
                    "SELECT agent_id, thread_id, model, updated_at, sort_order, agent_json FROM projection_agents ORDER BY sort_order, agent_id",
                )?;
                let agents = statement
                    .query_map([], |row| {
                        Ok(json!([
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, String>(5)?
                        ]))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut statement = connection.prepare("SELECT thread_id, agent_id, title, active_turn_id FROM projection_threads")?;
                let threads = statement
                    .query_map([], |row| {
                        Ok(json!([
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, Option<String>>(3)?
                        ]))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut statement = connection.prepare(
                    "SELECT thread_id, provider, external_session_id, model, effort, state, resume_cursor FROM projection_provider_sessions",
                )?;
                let sessions = statement
                    .query_map([], |row| {
                        Ok(json!([
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, String>(4)?,
                            row.get::<_, String>(5)?,
                            row.get::<_, Option<String>>(6)?
                        ]))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((events, receipts, agents, threads, sessions))
            })
            .expect("database rows");
        let (events, receipts, agents, threads, sessions) = rows;
        if let Some((sequence, _)) = events.last() {
            self.last_sequence = *sequence;
        }
        let events = Value::Array(events.into_iter().map(|(_, event)| event).collect());
        entry.insert("events".into(), self.norm.value(&events));
        let fresh: Vec<Value> = receipts
            .into_iter()
            .filter(|(command, _)| self.receipts.insert(command.clone()))
            .map(|(command, result)| json!([command, result]))
            .collect();
        entry.insert("receipts".into(), self.norm.value(&Value::Array(fresh)));
        for (key, value) in
            [("agents", agents), ("threads", threads), ("sessions", sessions), ("files", list_files(&self.root))]
        {
            let raw = serde_json::to_string(&value).unwrap();
            if self.previous.get(key) == Some(&raw) {
                continue;
            }
            self.previous.insert(key, raw);
            let mut normalized: Vec<Value> = value.iter().map(|item| self.norm.value(item)).collect();
            if key != "agents" {
                normalized.sort_by_key(|item| serde_json::to_string(item).unwrap());
            }
            entry.insert(key.into(), Value::Array(normalized));
        }
    }
}

async fn replay(scenario: &Value) -> Vec<String> {
    let folder = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(folder.path()).unwrap();
    let user_data = root.join("userData");
    let home = root.join("home");
    std::fs::create_dir_all(&user_data).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let mut replay = Replay {
        norm: Normalizer::new(&root),
        root,
        user_data,
        home,
        store: None,
        saved: HashMap::new(),
        last_sequence: 0,
        receipts: HashSet::new(),
        previous: HashMap::new(),
    };
    let name = scenario["name"].as_str().unwrap();
    let mut failures = Vec::new();
    for (index, expected) in scenario["steps"].as_array().unwrap().iter().enumerate() {
        let op = expected["op"].as_str().unwrap();
        let raw_args = expected.get("args").cloned().unwrap_or_else(|| json!([]));
        let args = replay.fill(&raw_args);
        let mut entry = Map::new();
        entry.insert("op".into(), json!(op));
        if let Some(args) = expected.get("args") {
            entry.insert("args".into(), args.clone());
        }
        if let Some(save) = expected.get("save") {
            entry.insert("save".into(), save.clone());
        }
        match replay.run(op, args.as_array().unwrap()).await {
            Ok(result) => {
                if let Some(save) = expected.get("save").and_then(Value::as_str)
                    && let Some(id) = result.get("id").and_then(Value::as_str)
                {
                    replay.saved.insert(save.to_string(), id.to_string());
                }
                entry.insert("result".into(), replay.norm.value(&js_value(result)));
            }
            Err(error) => {
                entry.insert("error".into(), replay.norm.value(&error_value(&error)));
            }
        }
        replay.observe(&mut entry);
        let actual = js_value(Value::Object(entry));
        let mut expected = js_value(expected.clone());
        rust_stored_text(&mut expected);
        if refused_a_damaged_agent(&expected) {
            assert_eq!(actual["events"][0][3], "agents.repaired", "{actual}");
            let agent = &actual["events"][0][4]["agents"][0];
            assert_eq!((&agent["name"], &agent["workspacePath"]), (&json!("Broken"), &json!("<root>/home/CodeBot/Agents/agent-<uuid:1>")), "{actual}");
            continue;
        }
        if serde_json::to_string(&actual).unwrap() != serde_json::to_string(&expected).unwrap() {
            failures.push(format!(
                "{name} step {index} ({op}):\n--- TypeScript\n{}\n--- Rust\n{}",
                serde_json::to_string_pretty(&expected).unwrap(),
                serde_json::to_string_pretty(&actual).unwrap()
            ));
            break;
        }
    }
    failures
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths and file modes")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_rust_store_replays_the_typescript_store() {
    let fixture = fixture();
    let only = std::env::var("STORE_SCENARIO").ok();
    let mut failures = Vec::new();
    for scenario in fixture["scenarios"].as_array().unwrap() {
        if only.as_deref().is_some_and(|only| scenario["name"] != only) {
            continue;
        }
        failures.extend(replay(scenario).await);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
