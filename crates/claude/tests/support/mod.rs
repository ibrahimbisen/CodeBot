#![allow(dead_code)]

use async_trait::async_trait;
use codebot_claude::agent::{AgentEvent, ClaudeAgentClient, ClaudeCli, ClaudeFailure, ClaudeHost, CliSource};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const PATIENCE: Duration = Duration::from_secs(20);

/// The app's side of the client: a home of its own, and the MCP servers that a test sets.
#[derive(Default)]
pub struct Host {
    pub home: PathBuf,
    pub environment: Mutex<Vec<(String, String)>>,
    pub servers: Mutex<Vec<(String, Value)>>,
    pub api_key: Mutex<Option<String>>,
    /// The free memory that the client sees, in percent. `None`: not known.
    pub free_memory: Mutex<Option<u64>>,
    /// While set, the check of a tool of another server waits for this channel and gives what it sends.
    pub gate: Mutex<Option<std::sync::mpsc::Receiver<Option<String>>>>,
}

#[async_trait]
impl ClaudeHost for Host {
    fn process_environment(&self) -> Vec<(String, String)> {
        let mut environment = vec![
            ("HOME".into(), self.home.to_string_lossy().into_owned()),
            ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
            ("CLAUDE_CONFIG_DIR".into(), self.home.join(".claude").to_string_lossy().into_owned()),
        ];
        environment.extend(self.environment.lock().unwrap().iter().cloned());
        environment
    }
    fn os_home(&self) -> PathBuf {
        self.home.clone()
    }
    async fn free_memory_percent(&self) -> Option<u64> {
        *self.free_memory.lock().unwrap()
    }
    fn external_tool_refusal(&self, _thread_id: &str, _turn_id: &str) -> Option<String> {
        let gate = self.gate.lock().unwrap().take()?;
        gate.recv_timeout(PATIENCE * 2).unwrap_or(None)
    }
    fn private_file_directory(&self) -> PathBuf {
        self.home.join("provider-state")
    }
    fn fallback_api_key(&self) -> Option<String> {
        self.api_key.lock().unwrap().clone()
    }
    async fn user_mcp_servers(&self, _agent_id: Option<String>, _computer_use: bool) -> Vec<(String, Value)> {
        self.servers.lock().unwrap().clone()
    }
}

/// A real client with the scripted CLI (`scripted-claude.cjs`): a message whose text is a JSON list is the script of the
/// CLI's answer.
pub struct World {
    pub folder: tempfile::TempDir,
    pub client: ClaudeAgentClient,
    pub host: Arc<Host>,
    pub seen: Vec<AgentEvent>,
    events: mpsc::UnboundedReceiver<AgentEvent>,
    cursor: usize,
    log: PathBuf,
}

impl World {
    pub fn new() -> Self {
        let folder = tempfile::tempdir().expect("folder");
        let home = folder.path().join("home");
        std::fs::create_dir_all(home.join(".claude")).expect("home");
        std::fs::create_dir_all(folder.path().join("work")).expect("work");
        let log = folder.path().join("cli.log");
        std::fs::write(&log, "").expect("log");
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/support/scripted-claude.cjs");
        let launcher = folder.path().join("claude");
        std::fs::write(&launcher, format!("#!/bin/sh\nexec node \"{}\" \"$@\"\n", script.display())).expect("launcher");
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).expect("executable");
        let host = Arc::new(Host { home, ..Host::default() });
        host.environment.lock().unwrap().push(("SCRIPTED_CLAUDE_LOG".into(), log.to_string_lossy().into_owned()));
        let (client, events) = Self::client(&host, &launcher);
        Self { folder, client, host, seen: Vec::new(), events, cursor: 0, log }
    }

    fn client(host: &Arc<Host>, launcher: &Path) -> (ClaudeAgentClient, mpsc::UnboundedReceiver<AgentEvent>) {
        let cli = ClaudeCli {
            executable: launcher.to_string_lossy().into_owned(),
            version: "2.1.263".into(),
            source: CliSource::System,
            ..ClaudeCli::default()
        };
        let (client, events) = ClaudeAgentClient::new(host.clone(), cli);
        client.start();
        (client, events)
    }

    /// A new client of the same app, as after a restart of the provider.
    pub fn restart(&mut self) {
        (self.client, self.events) = Self::client(&self.host, &self.folder.path().join("claude"));
    }

    /// What `claude auth status` prints from now on, with exit code 0; without it the CLI is signed out.
    pub fn auth_status(&self, text: &str) {
        std::fs::write(format!("{}.auth", self.log.display()), text).expect("auth status");
    }

    pub fn folder(&self) -> &Path {
        self.folder.path()
    }

    pub fn cwd(&self) -> PathBuf {
        self.folder.path().join("work")
    }

    pub fn config_directory(&self) -> PathBuf {
        self.host.home.join(".claude")
    }

    /// The next start of the CLI fails with this text on its error output.
    pub fn fail_starts(&self, text: Option<&str>) {
        let marker = PathBuf::from(format!("{}.fail-start", self.log.display()));
        match text {
            Some(text) => std::fs::write(marker, text).expect("marker"),
            None => std::fs::remove_file(marker).expect("marker"),
        }
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, ClaudeFailure> {
        self.client.request(method, params, None).await
    }

    fn thread_params(&self, extra: Value) -> Value {
        let mut params = json!({"cwd": self.cwd().to_string_lossy(), "model": "haiku"});
        for (key, value) in extra.as_object().cloned().unwrap_or_default() {
            params[key] = value;
        }
        params
    }

    pub async fn start(&self, extra: Value) -> String {
        let started = self.request("thread/start", self.thread_params(extra)).await.expect("thread/start");
        started["thread"]["id"].as_str().expect("thread id").to_string()
    }

    pub async fn resume(&self, thread: &str, extra: Value) -> Result<Value, ClaudeFailure> {
        let mut params = self.thread_params(extra);
        params["threadId"] = json!(thread);
        self.request("thread/resume", params).await
    }

    pub async fn try_say(&self, thread: &str, text: &str) -> Result<String, ClaudeFailure> {
        let params = json!({"threadId": thread, "input": [{"type": "text", "text": text}]});
        let started = self.request("turn/start", params).await?;
        Ok(started["turn"]["id"].as_str().expect("turn id").to_string())
    }

    /// Starts a turn with a message, and gives the id of the turn.
    pub async fn say(&self, thread: &str, text: &str) -> String {
        self.try_say(thread, text).await.expect("turn/start")
    }

    /// Starts a turn in which the CLI plays `steps`.
    pub async fn play(&self, thread: &str, steps: Value) -> String {
        self.say(thread, &steps.to_string()).await
    }

    pub async fn steer(&self, thread: &str, turn: &str, delivery: &str) {
        let input = json!([{"type": "text", "text": "steer this"}]);
        let params = json!({"threadId": thread, "expectedTurnId": turn, "clientUserMessageId": delivery, "input": input});
        self.request("turn/steer", params).await.expect("turn/steer");
    }

    async fn pull(&mut self, until: Instant) -> bool {
        match tokio::time::timeout(until.saturating_duration_since(Instant::now()), self.events.recv()).await {
            Ok(Some(event)) => {
                self.seen.push(event);
                true
            }
            _ => false,
        }
    }

    /// The next event that `pick` takes; the events before it stay in [`World::seen`].
    pub async fn next<T>(&mut self, what: &str, pick: impl Fn(&AgentEvent) -> Option<T>) -> T {
        let until = Instant::now() + PATIENCE;
        loop {
            while self.cursor < self.seen.len() {
                self.cursor += 1;
                if let Some(found) = pick(&self.seen[self.cursor - 1]) {
                    return found;
                }
            }
            assert!(self.pull(until).await, "no {what}; events: {:#?}; CLI: {:#?}", self.seen, self.short_log());
        }
    }

    pub async fn notified(&mut self, method: &str) -> Value {
        self.next(method, |event| match event {
            AgentEvent::Notification { method: name, params } if name == method => Some(params.clone()),
            _ => None,
        })
        .await
    }

    /// The next request of the client to the app: its id and parameters.
    pub async fn asked(&mut self, method: &str) -> (String, Value) {
        self.next(method, |event| match event {
            AgentEvent::Request { id, method: name, params } if name == method => Some((id.clone(), params.clone())),
            _ => None,
        })
        .await
    }

    pub async fn cancelled(&mut self) -> String {
        self.next("cancelled request", |event| match event {
            AgentEvent::RequestCancelled { id } => Some(id.clone()),
            _ => None,
        })
        .await
    }

    /// The events of the next `time`, without a wish for one of them.
    pub async fn quiet(&mut self, time: Duration) -> Vec<AgentEvent> {
        let from = self.seen.len();
        let until = Instant::now() + time;
        while self.pull(until).await {}
        self.seen[from..].to_vec()
    }

    pub fn log(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(&self.log).expect("log");
        text.lines().map(|line| serde_json::from_str(line).expect("log line")).collect()
    }

    fn entries(&self, kind: &str) -> Vec<Value> {
        self.log().iter().filter_map(|entry| entry.get(kind).cloned()).collect()
    }

    fn short_log(&self) -> Vec<Value> {
        self.log()
            .into_iter()
            .map(|mut entry| {
                if let Some(launch) = entry.get_mut("launch").and_then(Value::as_object_mut) {
                    launch.remove("env");
                }
                entry
            })
            .collect()
    }

    pub fn launches(&self) -> Vec<Value> {
        self.entries("launch")
    }

    pub fn users(&self) -> Vec<Value> {
        self.entries("user")
    }

    pub fn controls(&self) -> Vec<Value> {
        self.entries("control")
    }

    /// The app's answer to the control request `id` of the CLI.
    pub async fn answer(&self, id: &str) -> Value {
        let find = || self.log().into_iter().find(|entry| entry["to"] == json!(id));
        self.until("an answer to the CLI", || find().is_some()).await;
        find().expect("answer")["answer"].clone()
    }

    pub fn runs(&self, thread: &str) -> bool {
        self.client.thread_processes().iter().any(|(id, _)| id == thread)
    }

    pub async fn until(&self, what: &str, check: impl Fn() -> bool) {
        let until = Instant::now() + PATIENCE;
        while !check() {
            assert!(Instant::now() < until, "not {what}; CLI: {:#?}", self.short_log());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// Whether a process still runs (a signal of 0 asks only).
pub fn alive(pid: &Value) -> bool {
    std::process::Command::new("/bin/kill").args(["-0", &pid.to_string()]).stderr(std::process::Stdio::null()).status().is_ok_and(|status| status.success())
}

pub fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("file")).expect("json")
}
