//! The trust rules of the explorer params (review RP-001, RP-002, RP-003): a core with its own folder source gets the
//! renderer's params as the page sent them, so it never reads `folders` or `searchPath` from them; the TypeScript main
//! process of the Electron app (no folder source) still sends both. `subscriber` keeps one watch per window.
use codebot_bridge::server::{Registry, ServerConfig, serve};
use codebot_workspace::handlers::FolderSource;
use codebot_workspace::{Workspace, WorkspaceConfig, register};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

struct Client {
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    workspace: Arc<Workspace>,
    next: u64,
    events: Vec<Value>,
}

impl Client {
    async fn start(config: WorkspaceConfig) -> Self {
        let workspace = Workspace::new(config);
        let mut registry = Registry::with_builtin();
        register(&mut registry, workspace.clone());
        let (client, server_side) = tokio::io::duplex(1 << 20);
        let (sr, sw) = tokio::io::split(server_side);
        tokio::spawn(serve(BufReader::new(sr), sw, registry, ServerConfig::default(), CancellationToken::new()));
        let (cr, write) = tokio::io::split(client);
        let mut lines = BufReader::new(cr).lines();
        let _ready = lines.next_line().await.unwrap().unwrap();
        Self { write, lines, workspace, next: 0, events: vec![] }
    }

    async fn read(&mut self, wait: Duration) -> Option<Value> {
        let line = tokio::time::timeout(wait, self.lines.next_line()).await.ok()?.unwrap()?;
        Some(serde_json::from_str(&line).unwrap())
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        self.next += 1;
        let id = self.next;
        let request = json!({ "id": id, "method": method, "params": params });
        self.write.write_all(format!("{request}\n").as_bytes()).await.unwrap();
        loop {
            let message = self.read(Duration::from_secs(20)).await.expect("an answer in time");
            if message.get("event").is_some() {
                self.events.push(message);
            } else if message["id"] == id {
                return match message.get("error") {
                    Some(error) => Err(error.clone()),
                    None => Ok(message["result"].clone()),
                };
            }
        }
    }

    async fn ok(&mut self, method: &str, params: Value) -> Value {
        self.call(method, params).await.unwrap_or_else(|error| panic!("{method}: {error}"))
    }

    async fn next_event(&mut self, wait: Duration) -> Option<Value> {
        if !self.events.is_empty() {
            return Some(self.events.remove(0));
        }
        loop {
            let message = self.read(wait).await?;
            if message.get("event").is_some() {
                return Some(message);
            }
        }
    }

    async fn drain(&mut self) {
        self.events.clear();
        while self.read(Duration::from_millis(400)).await.is_some() {}
    }
}

fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap()
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn own_folders(folders: Vec<String>) -> WorkspaceConfig {
    let source: FolderSource = Arc::new(move |_agent, _fresh| Some(folders.clone()));
    WorkspaceConfig { folders: Some(source), coalesce: Duration::from_millis(60), ..WorkspaceConfig::default() }
}

fn scope() -> Value {
    json!({ "agentId": "agent-1" })
}

#[tokio::test]
async fn a_core_with_its_own_folders_never_takes_the_folders_of_a_page() {
    let project = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let (project, elsewhere_root) = (real(project.path()), real(elsewhere.path()));
    let secret = elsewhere_root.join("secret.txt");
    std::fs::write(&secret, "private").unwrap();
    let mut client = Client::start(own_folders(vec![text(&project)])).await;
    let page = |payload: Value| json!({ "serverId": "local", "payload": payload, "folders": [text(&elsewhere_root)] });

    let roots = client.ok("explorer:roots", page(scope())).await;
    let paths: Vec<&str> = roots["roots"].as_array().unwrap().iter().filter_map(|root| root["path"].as_str()).collect();
    assert_eq!(paths, [text(&project)], "{roots}");
    let read = client.call("explorer:read", page(json!({ "scope": scope(), "path": text(&secret) }))).await;
    let refused = read.expect_err("a page read a file outside the agent's folders");
    assert_eq!((refused["message"].as_str(), refused["data"]["reason"].as_str()), (Some("This path is not in the folders of the project."), Some("outside")));
    let write = json!({
        "scope": scope(), "path": text(&secret), "content": "changed by a page", "encoding": "utf8", "bom": false,
        "lineEnding": "lf", "expected": null,
    });
    let written = client.call("explorer:write", page(write)).await;
    assert_eq!(written.expect_err("a page wrote outside the agent's folders")["data"]["reason"], "outside");
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "private");
    // The agent's own folder still works with the same params.
    let inside = project.join("note.txt");
    std::fs::write(&inside, "mine").unwrap();
    let own = client.ok("explorer:read", page(json!({ "scope": scope(), "path": text(&inside) }))).await;
    assert_eq!(own["text"]["content"], "mine");
    client.workspace.close().await;
}

#[tokio::test]
async fn the_file_tree_opens_with_the_folders_of_this_moment() {
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let now = vec![text(&real(first.path())), text(&real(second.path()))];
    let last_read = std::sync::Mutex::new(now[..1].to_vec());
    let folders = now.clone();
    let source: FolderSource = Arc::new(move |_agent, fresh| {
        let mut last_read = last_read.lock().unwrap();
        if fresh {
            *last_read = folders.clone();
        }
        Some(last_read.clone())
    });
    let mut client = Client::start(WorkspaceConfig { folders: Some(source), ..WorkspaceConfig::default() }).await;
    let roots = client.ok("explorer:roots", json!({ "serverId": "local", "payload": scope() })).await;
    let paths: Vec<&str> = roots["roots"].as_array().unwrap().iter().filter_map(|root| root["path"].as_str()).collect();
    assert_eq!(paths, now);
    let list = json!({ "serverId": "local", "payload": { "scope": scope(), "path": now[1] } });
    assert_eq!(client.ok("explorer:list", list).await["total"], 0);
    client.workspace.close().await;
}

#[tokio::test]
async fn without_a_folder_source_the_main_process_sends_the_folders() {
    let elsewhere = tempfile::tempdir().unwrap();
    let root = real(elsewhere.path());
    std::fs::write(root.join("a.txt"), "a").unwrap();
    let mut client = Client::start(WorkspaceConfig::default()).await;
    let read = client
        .ok("explorer:read", json!({ "serverId": "local", "payload": { "scope": scope(), "path": text(&root.join("a.txt")) }, "folders": [text(&root)] }))
        .await;
    assert_eq!(read["text"]["content"], "a");
    let unknown = client.call("explorer:read", json!({ "serverId": "local", "payload": { "scope": scope(), "path": text(&root.join("a.txt")) } })).await;
    assert_eq!(unknown.expect_err("no folders, no source")["message"], "The agent of this file tree does not exist.");
    client.workspace.close().await;
}

/// A folder with an executable `git` that leaves a marker file when it runs.
#[cfg(unix)]
fn fake_git(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let marker = dir.join("ran");
    let program = dir.join("git");
    std::fs::write(&program, format!("#!/bin/sh\necho ran > '{}'\nexit 1\n", marker.display())).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    marker
}

#[cfg(unix)]
#[tokio::test]
async fn a_page_cannot_choose_the_git_program() {
    let project = tempfile::tempdir().unwrap();
    let tools = tempfile::tempdir().unwrap();
    let project = real(project.path());
    let marker = fake_git(tools.path());
    let status = json!({ "scope": scope(), "root": text(&project), "ignored": false });

    let mut core = Client::start(own_folders(vec![text(&project)])).await;
    let page = json!({ "serverId": "local", "payload": status, "searchPath": text(tools.path()) });
    let _ = core.call("explorer:git-status", page).await;
    assert!(!marker.exists(), "the core ran the page's own git");
    core.workspace.close().await;

    // The Electron main process sends its login shell's PATH; that one is used (control: the fake git would run).
    let mut sidecar = Client::start(WorkspaceConfig::default()).await;
    let main = json!({ "serverId": "local", "payload": status, "folders": [text(&project)], "searchPath": text(tools.path()) });
    let _ = sidecar.call("explorer:git-status", main).await;
    assert!(marker.exists(), "the main process's PATH was not used");
    sidecar.workspace.close().await;
}

/// The windows that the next changes go to, until the watch is quiet.
async fn windows_told(client: &mut Client) -> Vec<String> {
    let mut windows = Vec::new();
    let mut wait = Duration::from_secs(5);
    while let Some(event) = client.next_event(wait).await {
        assert_eq!(event["event"], "explorer:changed");
        windows.push(event["payload"]["subscriber"].as_str().unwrap().to_owned());
        wait = Duration::from_millis(600);
    }
    windows.sort();
    windows.dedup();
    windows
}

#[tokio::test]
async fn each_window_keeps_its_own_watch() {
    let dir = tempfile::tempdir().unwrap();
    let root = real(dir.path());
    std::fs::create_dir(root.join("sub")).unwrap();
    let mut client = Client::start(own_folders(vec![text(&root)])).await;
    let call = |payload: Value, window: &str| json!({ "serverId": "local", "payload": payload, "subscriber": window });
    let sub = text(&root.join("sub"));
    client.ok("explorer:watch", call(json!({ "scope": scope(), "expanded": [sub] }), "main")).await;
    client.ok("explorer:watch", call(json!({ "scope": scope(), "expanded": [] }), "chat-agent-1")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    client.drain().await;

    // Each window of the agent's watch hears of a change (Electron: the session watches the union of the windows'
    // expanded folders and tells every window), the change in `sub` too, which only the main window expanded.
    std::fs::write(root.join("top.txt"), "x").unwrap();
    assert_eq!(windows_told(&mut client).await, ["chat-agent-1", "main"]);
    std::fs::write(root.join("sub").join("inner.txt"), "x").unwrap();
    assert_eq!(windows_told(&mut client).await, ["chat-agent-1", "main"]);

    // The chat window closes its file panel: the main window's watch goes on, with its expanded folder.
    client.ok("explorer:unwatch", call(scope(), "chat-agent-1")).await;
    std::fs::write(root.join("sub").join("new.txt"), "x").unwrap();
    assert_eq!(windows_told(&mut client).await, ["main"]);

    // The main window reloads: the shell releases its watches.
    client.ok("workspace:explorer.release", json!({ "subscriber": "main" })).await;
    assert_eq!(client.workspace.watcher_count_for_tests(), 0);
    std::fs::write(root.join("sub").join("later.txt"), "x").unwrap();
    assert!(client.next_event(Duration::from_millis(800)).await.is_none(), "no events after the release");
    client.workspace.close().await;
}

#[tokio::test]
async fn a_watch_without_a_window_is_the_main_process() {
    let dir = tempfile::tempdir().unwrap();
    let root = real(dir.path());
    let mut client = Client::start(WorkspaceConfig { coalesce: Duration::from_millis(60), ..WorkspaceConfig::default() }).await;
    let params = json!({ "serverId": "local", "payload": { "scope": scope(), "expanded": [] }, "folders": [text(&root)] });
    client.ok("explorer:watch", params).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::write(root.join("x.txt"), "x").unwrap();
    let event = client.next_event(Duration::from_secs(5)).await.expect("a change");
    assert_eq!(event["payload"]["subscriber"], "main");
    for bad in [json!(5), json!(""), json!("w".repeat(129))] {
        let params = json!({ "serverId": "local", "payload": scope(), "folders": [text(&root)], "subscriber": bad });
        let refused = client.call("explorer:unwatch", params).await.expect_err("a bad subscriber");
        assert_eq!(refused["code"], -32602, "{refused}");
    }
    client.workspace.close().await;
}
