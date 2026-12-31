//! Replays `tests/fixtures/mailbox-store.json` (recorded from the TypeScript `MailboxStore` on a real database by
//! `tools/record-mailbox-store.ts`) on the Rust mailbox: each step's result or error (with its reference), the new
//! events and command receipts, the rows of the mailbox tables as stored (the JSON columns as text), and the files under
//! the folder. The races start each step at once, in order (a step runs until it waits for the disk), then end them all.
//! The recorder's header describes the format and the normalization.
//!
//! Unix only: the recording has the unix modes of the files (`chmod` steps, the 0700 and 0600 of the store).
#![cfg(unix)]
use codebot_agent_host::error::AgentError;
use codebot_agent_host::mailbox::{EnqueueInput, Io, Mailbox};
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::{AppServices, ServiceError};
use codebot_agent_host::store::StoreDb;
use codebot_db::endpoints::MainDb;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

const START: i64 = 1_765_000_000_000;
/// The folders of the agent store's start in a host scenario (left out of the listing: the recorder has no store).
const STORE_PATHS: &[&str] = &[
    "home/CodeBot/Agents/",
    "home/CodeBot/Downloads/",
    "userData/agent-duplications/",
    "userData/agent-profile-creations/",
    "userData/avatars/",
];
/// The replays pin the process clock (`set_test_now_millis`): one at a time.
static CLOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const APP_VERSION: &str = "0.0.0-test";

fn fixture() -> Value {
    fixture_file("mailbox-store.json")
}

fn fixture_file(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    codebot_agent_host::files::js_json_parse(&std::fs::read_to_string(path).expect("fixture")).expect("fixture JSON")
}

/// The normalization of the recorder (`normalizer(root)`): the folder is `<root>`, each UUID `<uuid:n>` and each queue
/// save hash `<hash:n>` (n in the order of first appearance); `peek` numbers no new UUID (`<uuid:?>`).
struct Normalizer {
    root: String,
    ids: HashMap<String, usize>,
    hashes: HashMap<String, usize>,
    uuid: Regex,
    save_hash: Regex,
    hex64: Regex,
}

impl Normalizer {
    fn new(root: &Path) -> Self {
        Self {
            root: root.display().to_string(),
            ids: HashMap::new(),
            hashes: HashMap::new(),
            uuid: Regex::new(r"(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap(),
            save_hash: Regex::new(r#"("saveHash":")([0-9a-f]{64})""#).unwrap(),
            hex64: Regex::new(r"^[0-9a-f]{64}$").unwrap(),
        }
    }

    fn hash(&mut self, value: &str) -> String {
        let next = self.hashes.len() + 1;
        let number = *self.hashes.entry(value.to_string()).or_insert(next);
        format!("<hash:{number}>")
    }

    fn text(&mut self, value: &str) -> String {
        let rooted = value.replace(&self.root, "<root>");
        let mut out = String::new();
        let mut last = 0;
        let found: Vec<(usize, usize, String)> =
            self.uuid.find_iter(&rooted).map(|m| (m.start(), m.end(), m.as_str().to_lowercase())).collect();
        for (start, end, key) in found {
            out.push_str(&rooted[last..start]);
            let next = self.ids.len() + 1;
            let number = *self.ids.entry(key).or_insert(next);
            out.push_str(&format!("<uuid:{number}>"));
            last = end;
        }
        out.push_str(&rooted[last..]);
        let found: Vec<(usize, usize, String, String)> = self
            .save_hash
            .captures_iter(&out)
            .map(|c| (c.get(0).unwrap().start(), c.get(0).unwrap().end(), c[1].to_string(), c[2].to_string()))
            .collect();
        let mut masked = String::new();
        let mut last = 0;
        for (start, end, head, value) in found {
            masked.push_str(&out[last..start]);
            let hash = self.hash(&value);
            masked.push_str(&format!("{head}{hash}\""));
            last = end;
        }
        masked.push_str(&out[last..]);
        masked
    }

    fn peek(&self, value: &str) -> String {
        let rooted = value.replace(&self.root, "<root>");
        self.uuid
            .replace_all(&rooted, |m: &regex::Captures<'_>| match self.ids.get(&m[0].to_lowercase()) {
                Some(number) => format!("<uuid:{number}>"),
                None => "<uuid:?>".to_string(),
            })
            .into_owned()
    }

    fn value(&mut self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(text)),
            Value::Array(items) => Value::Array(items.iter().map(|item| self.value(item)).collect()),
            Value::Object(map) => {
                let mut out = Map::new();
                for (key, item) in map {
                    let name = self.text(key);
                    let item = match item {
                        Value::String(hash) if key == "saveHash" && self.hex64.is_match(hash) => Value::String(self.hash(hash)),
                        _ => self.value(item),
                    };
                    out.insert(name, item);
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }
}

/// `sortedFiles(files, peek)`: the files in the order of their normalized text (UTF-16 code units, as JavaScript).
fn sorted_files(files: Vec<Value>, norm: &Normalizer) -> Vec<Value> {
    let mut keyed: Vec<(Vec<u16>, Value)> =
        files.into_iter().map(|file| (norm.peek(file.as_str().unwrap_or_default()).encode_utf16().collect(), file)).collect();
    keyed.sort_by(|left, right| left.0.cmp(&right.0));
    keyed.into_iter().map(|(_, file)| file).collect()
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

/// `listFiles(root)`: every path under the folder, sorted by name in each folder, without the database files.
/// `withoutRoot(bytes, root)`: each copy of the root folder's path is `<root>`, so a size does not depend on the
/// temporary folder.
fn without_root(bytes: &[u8], root: &str) -> Vec<u8> {
    let needle = root.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if !needle.is_empty() && bytes[at..].starts_with(needle) {
            out.extend_from_slice(b"<root>");
            at += needle.len();
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    out
}

fn list_files(root: &Path) -> Vec<Value> {
    use std::os::unix::fs::PermissionsExt;
    fn walk(folder: &Path, prefix: &str, root: &str, found: &mut Vec<Value>) {
        let mut names: Vec<String> =
            std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        for name in names {
            let path = folder.join(&name);
            let relative = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            if relative.starts_with("userData/codebot.db") {
                continue;
            }
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let mode = format!("{:o}", meta.permissions().mode() & 0o777);
            if meta.file_type().is_symlink() {
                found.push(json!(format!("{relative} -> {}", std::fs::read_link(&path).unwrap().display())));
            } else if meta.is_dir() {
                // Known deviation of codebot-db (AGENT-STORE's request of 2026-12-10 in integration-health.md):
                // `CodeBotDb::open_with` sets the user data folder to 0700, where TS `mkdir(.., { recursive: true,
                // mode: 0o700 })` keeps the mode of the folder that exists (the recorder made it, 755).
                let mode = if relative == "userData" { String::from("755") } else { mode };
                found.push(json!(format!("{relative}/ {mode}")));
                walk(&path, &relative, root, found);
            } else {
                let bytes = without_root(&std::fs::read(&path).unwrap(), root);
                // `bytes.toString("utf8")`: a bad sequence is U+FFFD.
                let shown = match String::from_utf8_lossy(&bytes) {
                    text if bytes.len() <= 400 && !bytes.contains(&0) => serde_json::to_string(&text).unwrap(),
                    _ => format!("{} bytes", bytes.len()),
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

type StepFuture<'a> = Pin<Box<dyn Future<Output = Result<Value, AgentError>> + 'a>>;

fn text(args: &[Value], index: usize) -> String {
    args.get(index).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn opt_text(args: &[Value], index: usize) -> Option<String> {
    args.get(index).and_then(Value::as_str).map(str::to_string)
}

fn strings(args: &[Value], index: usize) -> Vec<String> {
    args.get(index)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn some(value: Option<Value>) -> Value {
    value.unwrap_or(Value::Null)
}

/// One step on the mailbox: a sync method runs at the first poll; an async one runs until it waits for the disk.
fn mailbox_step<'a>(mailbox: &'a Mailbox, op: &str, args: Vec<Value>) -> StepFuture<'a> {
    let io = Io::Spawn;
    let op = op.to_string();
    Box::pin(async move {
        let a = &args;
        let value = match op.as_str() {
            "enqueue" => mailbox.enqueue(EnqueueInput::from_value(&a[0]), io).await?,
            "prepareAttachments" => Value::Array(mailbox.prepare_attachments(strings(a, 0), io).await?),
            "deleteStoredFile" => {
                mailbox.delete_stored_file(&text(a, 0), io).await?;
                Value::Null
            }
            "discardDraft" => {
                mailbox.discard_draft(&text(a, 0), io).await?;
                Value::Null
            }
            "deleteAgentData" => {
                mailbox.delete_agent_data(&text(a, 0), &strings(a, 1), io).await?;
                Value::Null
            }
            "updateQueuedMessage" => {
                let sender = a.get(6).filter(|value| !value.is_null()).cloned();
                mailbox
                    .update_queued_message(
                        &text(a, 0),
                        &text(a, 1),
                        &text(a, 2),
                        &strings(a, 3),
                        &strings(a, 4),
                        opt_text(a, 5).as_deref(),
                        sender,
                        io,
                    )
                    .await?;
                Value::Null
            }
            "deleteTaskMessages" => {
                mailbox.delete_task_messages(&text(a, 0), &text(a, 1), io).await?;
                Value::Null
            }
            "answerFailedRequest" => {
                // taskOpen: the task ids of a[3]; agentExists: every agent but those of a[4].
                let (open, missing) = (strings(a, 3), strings(a, 4));
                let flag = |index: usize| a.get(index).and_then(Value::as_bool).unwrap_or(false);
                let answered = mailbox.answer_failed_request(
                    &text(a, 0),
                    |task| open.iter().any(|id| id == task),
                    |agent| !missing.iter().any(|id| id == agent),
                    flag(1),
                    flag(2),
                )?;
                some(answered.map(Value::String))
            }
            "block" => {
                mailbox.with(|m| m.block_agent_deliveries(&text(a, 0)));
                Value::Null
            }
            "release" => {
                mailbox.with(|m| m.release_agent_deliveries(&text(a, 0)));
                Value::Null
            }
            other => mailbox.with(|m| -> Result<Value, AgentError> {
                Ok(match other {
                    "listQueue" => m.list_queue(&text(a, 0))?,
                    "listActiveQueues" => {
                        let failed: HashMap<String, String> = a[1]
                            .as_object()
                            .map(|map| map.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect())
                            .unwrap_or_default();
                        Value::Array(m.list_active_queues(&strings(a, 0), &failed)?)
                    }
                    "queuedPositions" => json!(m.queued_positions()),
                    "receiptForKey" => some(m.receipt_for_key(&text(a, 0))?),
                    "forgetIdempotencyKey" => {
                        m.forget_idempotency_key(&text(a, 0));
                        Value::Null
                    }
                    "nextQueued" => some(m.next_queued(&text(a, 0), opt_text(a, 1).as_deref())?),
                    "reorderQueue" => {
                        m.reorder_queue(&text(a, 0), &strings(a, 1))?;
                        Value::Null
                    }
                    "cancel" | "cancelNow" => {
                        m.cancel_now(&text(a, 0), &text(a, 1))?;
                        Value::Null
                    }
                    "setReaction" => {
                        m.set_reaction(&text(a, 0), &text(a, 1), &a[2], opt_text(a, 3).as_deref())?;
                        Value::Null
                    }
                    "getDelivery" => some(m.get_delivery(&text(a, 0))?),
                    "markStarting" => {
                        m.mark_starting(&text(a, 0))?;
                        Value::Null
                    }
                    "markRunning" => {
                        m.mark_running(&text(a, 0), &text(a, 1))?;
                        Value::Null
                    }
                    "markTerminal" => {
                        m.mark_terminal(&text(a, 0), &text(a, 1), opt_text(a, 2).as_deref())?;
                        Value::Null
                    }
                    "hasUnfinishedDelivery" => json!(m.has_unfinished_delivery(&text(a, 0))),
                    "findDeliveriesByTurn" => Value::Array(m.find_deliveries_by_turn(&text(a, 0), &text(a, 1))?),
                    "unresolvedDeliveries" => Value::Array(m.unresolved_deliveries()?),
                    "restoreQueued" => {
                        m.restore_queued(&text(a, 0))?;
                        Value::Null
                    }
                    "markSteering" => {
                        m.mark_steering(&text(a, 0), &text(a, 1))?;
                        Value::Null
                    }
                    "restoreUnsteered" => {
                        m.restore_unsteered(&text(a, 0), &text(a, 1))?;
                        Value::Null
                    }
                    "beginQueueEdit" => {
                        m.begin_queue_edit(&text(a, 0), &text(a, 1), &text(a, 2))?;
                        Value::Null
                    }
                    "retainQueueEditAttachments" => {
                        m.retain_queue_edit_attachments(&text(a, 0), &text(a, 1), &text(a, 2), &strings(a, 3))?;
                        Value::Null
                    }
                    "finishQueueEdit" => {
                        m.finish_queue_edit(&text(a, 0), &text(a, 1), &text(a, 2))?;
                        Value::Null
                    }
                    "finishedQueueEditAction" => json!(m.finished_queue_edit_action(&text(a, 0), &text(a, 1), &text(a, 2))),
                    "matchesFinishedQueueSave" => json!(m.matches_finished_queue_save(
                        &text(a, 0),
                        &text(a, 1),
                        &text(a, 2),
                        &text(a, 3),
                        &strings(a, 4),
                        &strings(a, 5)
                    )),
                    "agentsWithEditHolds" => json!(m.agents_with_edit_holds()),
                    "requeueAfterRestart" => json!(m.requeue_after_restart(&text(a, 0), a[1].as_bool().unwrap_or(false))?),
                    "recoverAsInterrupted" => {
                        m.recover_as_interrupted(&text(a, 0), &text(a, 1))?;
                        Value::Null
                    }
                    "reactionsFor" => {
                        Value::Object(m.reactions_for(&text(a, 0)).into_iter().map(|(id, items)| (id, Value::Array(items))).collect())
                    }
                    "listStoredFiles" => Value::Array(m.list_stored_files()),
                    "requeueRefused" => {
                        let resume = a.get(1).filter(|value| !value.is_null()).cloned();
                        m.requeue_refused(&text(a, 0), resume, a.get(2).and_then(Value::as_bool).unwrap_or(false))?;
                        Value::Null
                    }
                    "requeueForPlan" => {
                        m.requeue_for_plan(&text(a, 0), &text(a, 1))?;
                        Value::Null
                    }
                    "settlePlanContinuations" => {
                        let lane = (a.len() > 1).then(|| a[1].as_str());
                        json!(m.settle_plan_continuations(&text(a, 0), lane)?)
                    }
                    "planContinuationsToStartWith" => Value::Array(m.plan_continuations_to_start_with(&text(a, 0))?),
                    "userMessagesToStartWith" => Value::Array(m.user_messages_to_start_with(&text(a, 0))?),
                    "markSteerFallback" => {
                        m.mark_steer_fallback(&text(a, 0), &text(a, 1))?;
                        Value::Null
                    }
                    "steeredIntoOtherWork" => json!(m.steered_into_other_work(&text(a, 0))),
                    "moveSteerToTurn" => json!(m.move_steer_to_turn(&text(a, 0), &text(a, 1))?),
                    "forgetIdempotencyKeys" => {
                        let cutoff = codebot_runtime::turn_lifecycle::util::date_parse(&text(a, 1)).map_or(f64::NAN, |ms| ms as f64);
                        m.forget_idempotency_keys(&text(a, 0), cutoff);
                        Value::Null
                    }
                    "moveToTask" => {
                        m.move_to_task(&text(a, 0), &text(a, 1), &text(a, 2))?;
                        Value::Null
                    }
                    "returnTaskAnswers" => json!(m.return_task_answers(&text(a, 0), &text(a, 1))?),
                    "queuedTaskIds" => json!(m.queued_task_ids(&text(a, 0))),
                    "laneQueuedIds" => json!(m.lane_queued_ids(&text(a, 0), opt_text(a, 1).as_deref())),
                    "taskWork" => Value::Object(
                        m.task_work(&text(a, 0))
                            .into_iter()
                            .map(|(id, work)| {
                                (id, json!({ "queuedMessages": work.queued_messages, "queue": work.queue, "active": work.active }))
                            })
                            .collect(),
                    ),
                    unknown => panic!("unknown op {unknown}"),
                })
            })?,
        };
        Ok(value)
    })
}

/// Polls `future` once (it runs until it waits): its outcome when it is done already.
fn poll_once(future: &mut StepFuture<'_>) -> Option<Result<Value, AgentError>> {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match future.as_mut().poll(&mut context) {
        std::task::Poll::Ready(outcome) => Some(outcome),
        std::task::Poll::Pending => None,
    }
}

/// A step of a race after its first poll: done (a sync method), or waiting.
enum Started<'a> {
    Done(Result<Value, AgentError>),
    Waiting(StepFuture<'a>),
}

const TABLE_KEYS: [&str; 6] = ["messages", "deliveries", "attachments", "queueState", "reactions", "outbox"];

/// What the hooks of a host scenario saw (the recorder's `emitted`, `drains` and `threadRequests`), and the deliveries
/// of a channel task (`queue.assign`).
#[derive(Default)]
struct Captured {
    emitted: Vec<Value>,
    drains: Vec<String>,
    thread_requests: Vec<String>,
    assigned: std::collections::HashSet<String>,
}

fn captured(captured: &Mutex<Captured>) -> std::sync::MutexGuard<'_, Captured> {
    captured.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Replay {
    root: PathBuf,
    user_data: PathBuf,
    shared: PathBuf,
    main: Option<Arc<MainDb>>,
    mailbox: Option<Mailbox>,
    /// A `layout: "host"` scenario: a whole agent host (its mailbox and its `AgentService`) in place of `mailbox`.
    host_layout: bool,
    host: Option<Arc<AgentHost>>,
    services: Option<AppServices>,
    captured: Arc<Mutex<Captured>>,
    saved: HashMap<String, Value>,
    now: i64,
    last_sequence: i64,
    seen_receipts: std::collections::HashSet<String>,
    previous: HashMap<String, String>,
    tables: Value,
}

impl Replay {
    fn lookup(&self, path: &str) -> Value {
        let mut parts = path.split('.');
        let mut value = self.saved.get(parts.next().unwrap_or_default()).cloned().unwrap_or(Value::Null);
        for key in parts {
            value = match &value {
                Value::Array(items) => key.parse::<usize>().ok().and_then(|i| items.get(i).cloned()).unwrap_or(Value::Null),
                Value::Object(map) => map.get(key).cloned().unwrap_or(Value::Null),
                _ => Value::Null,
            };
        }
        value
    }

    fn fill(&self, value: &Value) -> Value {
        let placeholder = Regex::new(r"\$\{([a-z0-9]+(?:\.[A-Za-z0-9]+)*)\}").unwrap();
        match value {
            Value::String(text) => {
                let root = self.root.display().to_string();
                if text == "${root}" {
                    return json!(root);
                }
                if let Some(whole) = Regex::new(r"^\$\{([a-z0-9]+(?:\.[A-Za-z0-9]+)*)\}$").unwrap().captures(text)
                    && &whole[1] != "root"
                {
                    return self.lookup(&whole[1]);
                }
                let rooted = text.replace("${root}", &root);
                let filled = placeholder.replace_all(&rooted, |captures: &regex::Captures<'_>| match self.lookup(&captures[1]) {
                    Value::String(text) => text,
                    other => other.to_string(),
                });
                Value::String(filled.into_owned())
            }
            Value::Array(items) => Value::Array(items.iter().map(|item| self.fill(item)).collect()),
            Value::Object(map) => Value::Object(map.iter().map(|(key, item)| (key.clone(), self.fill(item))).collect()),
            other => other.clone(),
        }
    }

    /// The events and receipts written so far count as seen.
    fn seen_store_start(&mut self) {
        let (sequence, commands) = self
            .db()
            .with(|db| {
                let connection = db.connection();
                let sequence: i64 = connection.query_row("SELECT COALESCE(MAX(sequence), 0) FROM orchestration_events", [], |row| row.get(0))?;
                let mut statement = connection.prepare("SELECT command_id FROM orchestration_command_receipts")?;
                let commands = statement.query_map([], |row| row.get::<_, String>(0))?.collect::<Result<Vec<String>, _>>()?;
                Ok((sequence, commands))
            })
            .expect("the store's start");
        self.last_sequence = self.last_sequence.max(sequence);
        self.seen_receipts.extend(commands);
    }

    fn mailbox(&self) -> &Mailbox {
        match &self.host {
            Some(host) => host.mailbox(),
            None => self.mailbox.as_ref().expect("started"),
        }
    }

    fn db(&self) -> StoreDb {
        StoreDb::new(Arc::clone(self.main.as_ref().expect("started")), &self.user_data, APP_VERSION)
    }

    fn rows(&self, sql: &str) -> Vec<Value> {
        let texts = self
            .db()
            .with(|db| {
                let mut statement = db.connection().prepare(sql)?;
                let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
                rows.collect::<Result<Vec<String>, _>>().map_err(Into::into)
            })
            .expect("rows");
        texts.iter().map(|text| serde_json::from_str(text).expect("row JSON")).collect()
    }

    async fn start(&mut self) -> Result<Value, AgentError> {
        // The old database closes when its last handle goes (`db.close()`). A host has no stop yet: the old one stays,
        // unused.
        self.mailbox = None;
        self.host = None;
        self.services = None;
        self.main = None;
        let main = Arc::new(MainDb::new(None));
        self.main = Some(Arc::clone(&main));
        if self.host_layout {
            let services = AppServices::not_ready();
            let host = AgentHost::new(AgentHostConfig {
                user_data: self.user_data.clone(),
                home: self.root.join("home"),
                app_version: APP_VERSION.into(),
                db: main,
                services: services.clone(),
            });
            services.install_agents(host.clone());
            let seen = Arc::clone(&self.captured);
            host.observe_events_after(move |_: &Arc<AgentHost>, event: &Value| captured(&seen).emitted.push(event.clone()));
            let seen = Arc::clone(&self.captured);
            host.mailbox()
                .queue_state()
                .set_schedule_drain(Arc::new(move |_: &Arc<AgentHost>, agent: &str| captured(&seen).drains.push(agent.into())));
            let seen = Arc::clone(&self.captured);
            host.mailbox()
                .queue_state()
                .set_channel_assignment(Arc::new(move |delivery: &str| captured(&seen).assigned.contains(delivery)));
            let seen = Arc::clone(&self.captured);
            host.mailbox().sync_state().set_thread_requests_changed(Arc::new(move |_: &Arc<AgentHost>, agent: &str| {
                captured(&seen).thread_requests.push(agent.into())
            }));
            // The app starts its agent store before the mailbox (`startup.rs`); the recorder has no store. Its start
            // (folders, the one-time import and reset commands) is not part of the recording: its rows count as seen,
            // its folders stay out of the listing (`STORE_PATHS`).
            host.run(|host| async move { host.store().map(drop) }).await??;
            self.seen_store_start();
            captured(&self.captured).emitted.clear();
            host.run(|host| async move { host.mailbox().initialize(Io::Spawn).await }).await??;
            self.host = Some(host);
            self.services = Some(services);
            return Ok(Value::Null);
        }
        let mailbox = Mailbox::new(&self.user_data, &self.shared, self.db());
        mailbox.initialize(Io::Spawn).await?;
        self.mailbox = Some(mailbox);
        Ok(Value::Null)
    }

    async fn run(&mut self, op: &str, args: &[Value]) -> Result<Value, AgentError> {
        match op {
            "start" => self.start().await,
            "advance" => {
                self.now += args[0].as_i64().unwrap();
                Ok(Value::Null)
            }
            "sql" => {
                let sql = text(args, 0);
                self.db().with(|db| db.connection().execute_batch(&sql).map_err(Into::into))?;
                Ok(Value::Null)
            }
            "chmod" => {
                use std::os::unix::fs::PermissionsExt;
                let mode = u32::from_str_radix(&text(args, 1), 8).unwrap();
                std::fs::set_permissions(self.root.join(text(args, 0)), std::fs::Permissions::from_mode(mode)).unwrap();
                Ok(Value::Null)
            }
            "writeFile" | "writeBase64" => {
                let path = self.root.join(text(args, 0));
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let bytes = if op == "writeFile" { text(args, 1).into_bytes() } else { base64(&text(args, 1)) };
                std::fs::write(path, bytes).unwrap();
                Ok(Value::Null)
            }
            "race" => {
                let steps: Vec<(String, Vec<Value>)> = args[0]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|step| {
                        let filled = self.fill(step.get("args").unwrap_or(&json!([])));
                        (step["op"].as_str().unwrap().to_string(), filled.as_array().cloned().unwrap_or_default())
                    })
                    .collect();
                let mailbox = self.mailbox();
                let (polled, all_polled) = std::sync::mpsc::channel::<()>();
                let files_wait = tokio::task::spawn_blocking(move || all_polled.recv().is_err());
                let mut started: Vec<Started<'_>> = Vec::new();
                for (op, args) in steps {
                    let mut future = mailbox_step(mailbox, &op, args);
                    started.push(match poll_once(&mut future) {
                        Some(outcome) => Started::Done(outcome),
                        None => Started::Waiting(future),
                    });
                }
                drop(polled);
                assert!(files_wait.await.unwrap());
                let mut outcomes = Vec::new();
                for step in started {
                    let outcome = match step {
                        Started::Done(outcome) => outcome,
                        Started::Waiting(future) => future.await,
                    };
                    outcomes.push(match outcome {
                        Ok(value) => json!({ "result": value }),
                        Err(error) => json!({ "error": error_value(&error) }),
                    });
                }
                Ok(Value::Array(outcomes))
            }
            _ if op.starts_with("service.") => self.service(op, args).await,
            _ if op.starts_with("queue.") => self.queue(op, args).await,
            _ => mailbox_step(self.mailbox(), op, args.to_vec()).await,
        }
    }

    /// A `queue.*` step: the host's queue channel work (`mailbox::channels`, `mailbox::queue_controls`) on the agent
    /// thread, without the decoders (checked apart).
    async fn queue(&self, op: &str, a: &[Value]) -> Result<Value, AgentError> {
        use codebot_agent_host::mailbox::{channels, queue_controls};
        if op == "queue.assign" {
            captured(&self.captured).assigned.insert(text(a, 0));
            return Ok(Value::Null);
        }
        let host = Arc::clone(self.host.as_ref().expect("a host scenario"));
        let (op, a) = (op.to_string(), a.to_vec());
        host.run(move |host| async move {
            let failed = |failure: codebot_runtime::queue_controls::QueueFailure| AgentError::new(failure.message);
            Ok(match op.as_str() {
                "queue.listQueue" => channels::list_queue(&host, &text(&a, 0)),
                "queue.listActiveQueues" => Value::Array(channels::list_active_queues(&host, &strings(&a, 0))?),
                "queue.cancel" => {
                    queue_controls::cancel(&host, &text(&a, 0), &text(&a, 1)).map_err(failed)?;
                    Value::Null
                }
                "queue.edit" => queue_controls::edit(&host, &text(&a, 0), &a[1], a.get(2)).map_err(failed)?,
                "queue.update" => {
                    queue_controls::update(&host, &a[0], a.get(1)).map_err(failed)?;
                    Value::Null
                }
                "queue.reorder" => {
                    queue_controls::reorder(&host, &a[0]).map_err(failed)?;
                    Value::Null
                }
                other => panic!("unknown step {other}"),
            })
        })
        .await?
    }

    /// A `service.*` step: the `AgentService` method of the host (the recorder's TS wrappers of the same name).
    async fn service(&self, op: &str, a: &[Value]) -> Result<Value, AgentError> {
        let agents = self.services.as_ref().expect("a host scenario").agents();
        let failed = |error: ServiceError| {
            let mut failure = AgentError::new(error.message);
            failure.reference = error.reference;
            failure
        };
        let id = text(a, 0);
        Ok(match op {
            "service.prepareAttachments" => Value::Array(agents.prepare_attachments(strings(a, 0)).await.map_err(failed)?),
            "service.prepareImportedAttachments" => {
                let data = a[1].as_array().cloned().unwrap_or_default();
                Value::Array(agents.prepare_imported_attachments(strings(a, 0), data).await.map_err(failed)?)
            }
            "service.prepareVoiceRecording" => Value::Array(agents.prepare_voice_recording(base64(&id)).await.map_err(failed)?),
            "service.discardDraftAttachment" => {
                agents.discard_draft_attachment(&id).await.map_err(failed)?;
                Value::Null
            }
            "service.resolveAttachment" => some(agents.resolve_attachment(&id).await.map_err(failed)?),
            "service.workflowDelivery" => some(agents.workflow_delivery(&id).await),
            "service.workflowAttachmentPath" => some(agents.workflow_attachment_path(&id).await.map(Value::String)),
            "service.keepWorkflowPicture" => {
                let types = strings(a, 1);
                let types: Vec<&str> = types.iter().map(String::as_str).collect();
                Value::String(agents.keep_workflow_picture(&id, &types).await.map_err(failed)?)
            }
            "service.routineRunTurns" => some(agents.routine_run_turns(&id).await.map_err(failed)?),
            other => panic!("unknown step {other}"),
        })
    }

    /// The recorded entry of one step (without `op`, `args` and `save`).
    async fn step(&mut self, step: &Value, norm: &mut Normalizer) -> Map<String, Value> {
        let op = step["op"].as_str().unwrap();
        if op != "advance" {
            self.now += 1_000;
        }
        codebot_db::schema::set_test_now_millis(Some(self.now));
        let raw_args = step.get("args").cloned().unwrap_or(json!([]));
        let args = if op == "race" { raw_args } else { self.fill(&raw_args) };
        let outcome = self.run(op, args.as_array().unwrap()).await;
        codebot_db::schema::set_test_now_millis(Some(self.now));
        let mut entry = Map::new();
        match outcome {
            Ok(value) => {
                entry.insert("result".into(), norm.value(&value));
                if let Some(name) = step.get("save").and_then(Value::as_str) {
                    self.saved.insert(name.to_string(), value);
                }
            }
            Err(error) => {
                entry.insert("error".into(), norm.value(&error_value(&error)));
            }
        }
        if self.host_layout {
            let (emitted, drains, thread_requests) = {
                let mut seen = captured(&self.captured);
                (std::mem::take(&mut seen.emitted), std::mem::take(&mut seen.drains), std::mem::take(&mut seen.thread_requests))
            };
            if !emitted.is_empty() {
                entry.insert("emitted".into(), norm.value(&Value::Array(emitted)));
            }
            if !drains.is_empty() {
                entry.insert("drains".into(), json!(drains));
            }
            if !thread_requests.is_empty() {
                entry.insert("threadRequests".into(), json!(thread_requests));
            }
        }
        if self.main.is_none() {
            return entry;
        }
        let events = self.db()
            .with(|db| {
                let mut statement = db.connection().prepare(
                    "SELECT sequence, json_array(command_id, aggregate_type, aggregate_id, event_type, payload_json) FROM orchestration_events WHERE sequence > ? ORDER BY sequence",
                )?;
                let rows = statement.query_map([self.last_sequence], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?;
                rows.collect::<Result<Vec<(i64, String)>, _>>().map_err(Into::into)
            })
            .expect("events");
        if let Some((sequence, _)) = events.last() {
            self.last_sequence = *sequence;
        }
        let events: Vec<Value> = events.iter().map(|(_, row)| serde_json::from_str(row).unwrap()).collect();
        entry.insert("events".into(), norm.value(&Value::Array(events)));
        let receipts = self.db()
            .with(|db| {
                let mut statement = db.connection().prepare(
                    "SELECT command_id, json_array(command_id, result_json) FROM orchestration_command_receipts ORDER BY first_sequence, command_id",
                )?;
                let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
                rows.collect::<Result<Vec<(String, String)>, _>>().map_err(Into::into)
            })
            .expect("receipts");
        let mut fresh = Vec::new();
        for (command, row) in receipts {
            if self.seen_receipts.insert(command) {
                fresh.push(serde_json::from_str::<Value>(&row).unwrap());
            }
        }
        entry.insert("receipts".into(), norm.value(&Value::Array(fresh)));
        let mut snapshot: Vec<(&str, Value)> = Vec::new();
        for key in TABLE_KEYS {
            let sql = self.tables[key].as_str().expect("table SQL").to_string();
            snapshot.push((key, Value::Array(self.rows(&sql))));
        }
        snapshot.push(("files", Value::Null));
        for (key, listed) in snapshot {
            // The files are sorted when their turn comes: after the tables, whose new UUIDs are numbered first.
            let value = if key == "files" {
                let mut files = list_files(&self.root);
                if self.host_layout {
                    files.retain(|file| !file.as_str().is_some_and(|line| STORE_PATHS.iter().any(|path| line.starts_with(path))));
                }
                Value::Array(sorted_files(files, norm))
            } else {
                listed
            };
            let raw = value.to_string();
            if self.previous.get(key) == Some(&raw) {
                continue;
            }
            self.previous.insert(key.to_string(), raw);
            entry.insert(key.into(), norm.value(&value));
        }
        entry
    }
}

async fn replay(scenario: &Value, tables: &Value) -> Vec<String> {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let user_data = root.join("userData");
    std::fs::create_dir_all(&user_data).unwrap();
    let host_layout = scenario["layout"] == "host";
    let mut replay = Replay {
        shared: if host_layout { root.join("home").join("CodeBot").join("Shared") } else { root.join("shared") },
        user_data,
        root: root.clone(),
        main: None,
        mailbox: None,
        host_layout,
        host: None,
        services: None,
        captured: Arc::default(),
        saved: HashMap::new(),
        now: START,
        last_sequence: 0,
        seen_receipts: Default::default(),
        previous: HashMap::new(),
        tables: tables.clone(),
    };
    let mut norm = Normalizer::new(&root);
    let name = scenario["name"].as_str().unwrap();
    let mut failures = Vec::new();
    for (index, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
        let actual = replay.step(step, &mut norm).await;
        let expected: Map<String, Value> = step
            .as_object()
            .unwrap()
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "op" | "args" | "save"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        for key in expected.keys().chain(actual.keys()).collect::<std::collections::BTreeSet<_>>() {
            let (want, got) = (expected.get(key), actual.get(key));
            if want != got {
                failures.push(format!(
                    "{name} step {index} ({}) {key}:\n  want {}\n  got  {}",
                    step["op"],
                    want.map(Value::to_string).unwrap_or("-".into()),
                    got.map(Value::to_string).unwrap_or("-".into())
                ));
            }
        }
    }
    replay.mailbox = None;
    replay.host = None;
    replay.services = None;
    replay.main = None;
    failures
}

#[test]
fn the_queue_channels_decode_as_electron_does() {
    let fixture = fixture();
    let mut failures = Vec::new();
    for case in fixture["decoders"].as_array().unwrap() {
        let method = case["method"].as_str().unwrap();
        let payload = case.get("payload").cloned().unwrap_or(Value::Null);
        let got = match codebot_agent_host::mailbox::channels::decode(method, &payload) {
            Ok(value) => json!({ "value": value }),
            Err(error) => json!({ "error": error.message }),
        };
        let want: Value = case.as_object().unwrap().iter().filter(|(key, _)| matches!(key.as_str(), "value" | "error")).map(|(k, v)| (k.clone(), v.clone())).collect::<Map<_, _>>().into();
        if got != want {
            failures.push(format!("{method} {payload}: want {want} got {got}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_rust_mailbox_replays_the_typescript_mailbox() {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).max_blocking_threads(1).enable_all().build().unwrap();
    runtime.block_on(replays_the_typescript_mailbox());
}

async fn replays_the_typescript_mailbox() {
    let _clock = CLOCK.lock().await;
    let fixture = fixture();
    let mut failures = Vec::new();
    for scenario in fixture["scenarios"].as_array().unwrap() {
        failures.extend(replay(scenario, &fixture["tables"]).await);
    }
    codebot_db::schema::set_test_now_millis(None);
    assert!(failures.is_empty(), "{} differences:\n{}", failures.len(), failures.iter().take(80).cloned().collect::<Vec<_>>().join("\n"));
}

/// `tests/fixtures/mailbox-host.json`: the AgentService methods over the mailbox and the queue channels, on a whole
/// `AgentHost` (its hooks log the events, drains and thread request changes). [`CLOCK`] keeps it apart from the store
/// replay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_rust_host_replays_the_typescript_agent_service_and_queue_channels() {
    let _clock = CLOCK.lock().await;
    let fixture = fixture_file("mailbox-host.json");
    let mut failures = Vec::new();
    for scenario in fixture["scenarios"].as_array().unwrap() {
        failures.extend(replay(scenario, &fixture["tables"]).await);
    }
    codebot_db::schema::set_test_now_millis(None);
    assert!(failures.is_empty(), "{} differences:\n{}", failures.len(), failures.iter().take(80).cloned().collect::<Vec<_>>().join("\n"));
}

/// `attachmentOwners(id)`: the chats that have a file, for the access check of the Team API.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_owners_of_a_file_are_the_agents_and_channels_of_its_chats() {
    let _clock = CLOCK.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let user_data = temp.path().join("userData");
    std::fs::create_dir_all(&user_data).unwrap();
    let db = StoreDb::new(Arc::new(MainDb::new(None)), &user_data, APP_VERSION);
    let mailbox = Mailbox::new(&user_data, &temp.path().join("shared"), db);
    mailbox.initialize(Io::Spawn).await.unwrap();
    let source = temp.path().join("note.txt");
    std::fs::write(&source, "the file").unwrap();
    let owners = |id: &str| mailbox.with(|store| store.attachment_owners(id));
    let nobody = || (Vec::<String>::new(), Vec::<String>::new());
    let mut ids = Vec::new();
    for extra in [
        json!({ "sender": { "kind": "user" }, "recipientAgentIds": ["a1", "a2"] }),
        json!({ "sender": { "kind": "agent", "agentId": "a3" }, "recipientAgentIds": ["a1"] }),
        json!({ "sender": { "kind": "user" }, "recipientAgentIds": ["a1"], "channelId": "c1" }),
        json!({ "sender": { "kind": "agent", "agentId": "a3" }, "recipientAgentIds": ["a1"], "channelId": "c1" }),
    ] {
        let drafts = mailbox.prepare_attachments(vec![source.display().to_string()], Io::Spawn).await.unwrap();
        let id = drafts[0]["id"].as_str().unwrap().to_string();
        assert_eq!(owners(&id), nobody(), "a draft has no chat");
        let mut input = extra;
        input["text"] = json!("See the file");
        input["draftIds"] = json!([id]);
        mailbox.enqueue(EnqueueInput::from_value(&input), Io::Spawn).await.unwrap();
        // The sent file has its own id, not the id of the draft.
        let stored = mailbox.with(|store| store.list_stored_files());
        let sent = stored.iter().filter_map(|file| file["attachment"]["id"].as_str()).find(|id| !ids.iter().any(|known| known == id));
        ids.push(sent.expect("the sent file").to_string());
    }
    let list = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
    assert_eq!(owners(&ids[0]), (list(&["a1", "a2"]), list(&[])));
    assert_eq!(owners(&ids[1]), (list(&["a3", "a1"]), list(&[])));
    assert_eq!(owners(&ids[2]), (list(&[]), list(&["c1"])));
    assert_eq!(owners(&ids[3]), (list(&["a3"]), list(&[])));
    assert_eq!(owners("unknown"), nobody());
}

/// `attachment_chats(id)`: the chat of each recipient for a file that a person sent; a file of an agent message or a
/// channel has no chat (it stays closed for a member who reads only some chats).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_chats_of_a_file_are_the_threads_that_a_person_sent_it_to() {
    let _clock = CLOCK.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let user_data = temp.path().join("userData");
    std::fs::create_dir_all(&user_data).unwrap();
    let db = StoreDb::new(Arc::new(MainDb::new(None)), &user_data, APP_VERSION);
    let mailbox = Mailbox::new(&user_data, &temp.path().join("shared"), db);
    mailbox.initialize(Io::Spawn).await.unwrap();
    let source = temp.path().join("note.txt");
    std::fs::write(&source, "the file").unwrap();
    let mut ids = Vec::new();
    for extra in [
        json!({ "sender": { "kind": "user" }, "recipientAgentIds": ["a1"] }),
        json!({ "sender": { "kind": "user" }, "recipientAgentIds": ["a1"], "taskId": "t1" }),
        json!({ "sender": { "kind": "agent", "agentId": "a3" }, "recipientAgentIds": ["a1"] }),
        json!({ "sender": { "kind": "user" }, "recipientAgentIds": ["a1"], "channelId": "c1" }),
    ] {
        let drafts = mailbox.prepare_attachments(vec![source.display().to_string()], Io::Spawn).await.unwrap();
        let id = drafts[0]["id"].as_str().unwrap().to_string();
        let mut input = extra;
        input["text"] = json!("See the file");
        input["draftIds"] = json!([id]);
        mailbox.enqueue(EnqueueInput::from_value(&input), Io::Spawn).await.unwrap();
        let stored = mailbox.with(|store| store.list_stored_files());
        let sent = stored.iter().filter_map(|file| file["attachment"]["id"].as_str()).find(|id| !ids.iter().any(|known| known == id));
        ids.push(sent.expect("the sent file").to_string());
    }
    let chats = |id: &str| mailbox.with(|store| store.attachment_chats(id)).into_iter().map(|chat| (chat.agent_id, chat.task_id)).collect::<Vec<_>>();
    assert_eq!(chats(&ids[0]), vec![("a1".to_string(), None)]);
    assert_eq!(chats(&ids[1]), vec![("a1".to_string(), Some("t1".to_string()))]);
    assert!(chats(&ids[2]).is_empty(), "a file of an agent message has no chat");
    assert!(chats(&ids[3]).is_empty(), "a file of a channel has no chat");
    assert!(chats("unknown").is_empty());
}
