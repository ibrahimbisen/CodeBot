#![cfg(unix)]

use async_trait::async_trait;
use codebot_claude::agent::{AgentEvent, ClaudeAgentClient, ClaudeCli, ClaudeHost, CliSource, IdleRelease};
use codebot_claude::cloud_config::{CloudFiles, Limits, SetupFile, StartFolders, online_only_files};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

const AGENT: &str = "agent-1";

#[derive(Default)]
struct Cloud {
    online_only: Mutex<HashSet<PathBuf>>,
}

impl Cloud {
    fn holds(&self, path: &Path) -> bool {
        self.online_only.lock().unwrap().contains(path)
    }
}

#[async_trait]
impl CloudFiles for Cloud {
    async fn missing(&self, folders: &StartFolders) -> Vec<SetupFile> {
        online_only_files(folders, &|path| self.holds(path))
    }
    async fn still_missing(&self, files: Vec<SetupFile>) -> Vec<SetupFile> {
        files.into_iter().filter(|file| self.holds(&file.path)).collect()
    }
    async fn fetch(&self, _path: PathBuf) -> Result<(), String> {
        std::future::pending().await
    }
}

struct Host {
    home: PathBuf,
    cloud: Arc<Cloud>,
}

#[async_trait]
impl ClaudeHost for Host {
    fn process_environment(&self) -> Vec<(String, String)> {
        vec![
            ("HOME".into(), self.home.to_string_lossy().into_owned()),
            ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
            ("CLAUDE_CONFIG_DIR".into(), self.home.join(".claude").to_string_lossy().into_owned()),
        ]
    }
    fn os_home(&self) -> PathBuf {
        self.home.clone()
    }
    fn cloud_files(&self) -> Arc<dyn CloudFiles> {
        self.cloud.clone()
    }
    fn cloud_limits(&self) -> Limits {
        Limits {
            required: Duration::from_millis(600),
            optional: Duration::from_millis(400),
            notice_after: Duration::from_millis(100),
            poll: Duration::from_millis(20),
        }
    }
}

struct Setup {
    folder: tempfile::TempDir,
    cloud: Arc<Cloud>,
    client: ClaudeAgentClient,
    events: mpsc::UnboundedReceiver<AgentEvent>,
}

impl Setup {
    fn new(online_only: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path().join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        for name in ["settings.json", "agents/a.md"] {
            let file = folder.path().join("project/.claude").join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "{}").unwrap();
        }
        let fake = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../e2e/fixtures/fake-claude.cjs");
        let launcher = folder.path().join("claude");
        std::fs::write(&launcher, format!("#!/bin/sh\nexec node \"{}\" \"$@\"\n", fake.display())).unwrap();
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cloud = Arc::new(Cloud::default());
        cloud.online_only.lock().unwrap().insert(folder.path().join("project/.claude").join(online_only));
        let cli = ClaudeCli {
            executable: launcher.to_string_lossy().into_owned(),
            version: "2.1.263".into(),
            source: CliSource::System,
            ..ClaudeCli::default()
        };
        let (client, events) = ClaudeAgentClient::new(Arc::new(Host { home, cloud: cloud.clone() }), cli);
        client.set_idle_release(IdleRelease {
            after_turn: Duration::from_secs(60),
            own_turn: Duration::from_secs(60),
            check_every: Duration::from_millis(100),
        });
        client.start();
        Self { folder, cloud, client, events }
    }

    async fn start(&self) -> Result<String, String> {
        let params = json!({"cwd": self.folder.path().join("project"), "model": "haiku", "codebotAgentId": AGENT});
        let result = self.client.request("thread/start", params, None).await.map_err(|error| error.to_string())?;
        Ok(result["thread"]["id"].as_str().unwrap().to_string())
    }

    async fn turn(&mut self, thread: &str) -> Vec<Value> {
        let params = json!({"threadId": thread, "input": [{"type": "text", "text": "hello"}]});
        self.client.request("turn/start", params, None).await.unwrap();
        let mut warnings = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(60), self.events.recv()).await.unwrap().unwrap() {
                AgentEvent::Notification { method, params } if method == "warning" => warnings.push(params),
                AgentEvent::Notification { method, params } if method == "turn/completed" => {
                    assert_eq!(params["turn"]["status"], "completed");
                    return warnings;
                }
                _ => {}
            }
        }
    }

    fn download_all(&self) {
        self.cloud.online_only.lock().unwrap().clear();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_needed_file_stops_the_start_and_the_next_try_works() {
    let mut setup = Setup::new("settings.json");
    let text = setup.start().await.unwrap_err();
    assert!(text.starts_with("Claude needs 1 setup file") && text.contains(".claude/settings.json"), "{text}");
    let AgentEvent::Notification { method, params } = setup.events.recv().await.unwrap() else { panic!("no notice") };
    assert_eq!((method.as_str(), params["agentId"].as_str()), ("warning", Some(AGENT)));
    assert!(params["message"].as_str().unwrap().starts_with("Downloading 1 setup file"), "{params}");
    assert!(setup.client.thread_processes().is_empty());

    setup.download_all();
    let thread = setup.start().await.unwrap();
    assert!(setup.turn(&thread).await.is_empty());
    setup.client.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_optional_file_is_skipped_named_once_and_used_after_its_download() {
    let mut setup = Setup::new("agents/a.md");
    let thread = setup.start().await.unwrap();
    let warnings = setup.turn(&thread).await;
    let notes: Vec<&str> =
        warnings.iter().filter_map(|params| params["message"].as_str()).filter(|text| text.starts_with("Claude started without")).collect();
    assert_eq!(notes.len(), 1, "{warnings:?}");
    assert!(notes[0].ends_with("Files: .claude/agents/a.md"), "{}", notes[0]);
    assert!(!setup.client.thread_processes().is_empty(), "the process stays while the file is only in the cloud");

    setup.download_all();
    for _ in 0..100 {
        if setup.client.thread_processes().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(setup.client.thread_processes().is_empty(), "the process ends, so the next message reads the file");
    assert!(setup.turn(&thread).await.is_empty());
    setup.client.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_goes_on_after_its_new_settings_could_not_start_once() {
    let mut setup = Setup::new("none");
    let thread = setup.start().await.unwrap();
    setup.turn(&thread).await;

    let needed = setup.folder.path().join("project/.claude/settings.json");
    setup.cloud.online_only.lock().unwrap().insert(needed);
    let project = setup.folder.path().join("project");
    let params = json!({"threadId": thread, "cwd": project, "model": "haiku", "codebotAgentId": AGENT, "developerInstructions": "Be short."});
    let text = setup.client.request("thread/resume", params, None).await.unwrap_err().to_string();
    assert!(text.starts_with("Claude needs 1 setup file"), "{text}");

    setup.download_all();
    setup.turn(&thread).await;
    setup.client.stop().await;
}
