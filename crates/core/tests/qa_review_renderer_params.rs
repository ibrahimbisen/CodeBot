//! REVIEW-PORT checks of the renderer path of the Tauri shell: `ipc_invoke` sends the renderer's first argument to the
//! core unchanged (`core.request(&channel, first)` in `crates/tauri-shell/src/main.rs`). The bugs are in
//! `69bec9a41:docs/rust-migration/status/review-port.md`.
use codebot_bridge::server::{ServerConfig, serve};
use codebot_core::domain_endpoints::renderer_may_call;
use codebot_core::{Services, ServicesConfig};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf};
use tokio_util::sync::CancellationToken;

struct Client {
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    write: WriteHalf<DuplexStream>,
    next: u64,
}

impl Client {
    fn start(services: Services) -> (Self, codebot_core::Background) {
        let (client, server_side) = tokio::io::duplex(1 << 20);
        let (sr, sw) = tokio::io::split(server_side);
        tokio::spawn(serve(BufReader::new(sr), sw, services.registry, ServerConfig::default(), CancellationToken::new()));
        let (cr, write) = tokio::io::split(client);
        (Self { lines: BufReader::new(cr).lines(), write, next: 1 }, services.background)
    }

    /// One renderer call as the shell makes it: the method is on the renderer allow-list, the params are the
    /// renderer's first argument as it sent it.
    async fn renderer_call(&mut self, method: &str, params: Value) -> Value {
        assert!(renderer_may_call(method), "{method} is not a renderer method");
        let id = self.next;
        self.next += 1;
        let frame = format!("{}\n", json!({ "id": id, "method": method, "params": params }));
        self.write.write_all(frame.as_bytes()).await.unwrap();
        loop {
            let line = tokio::time::timeout(Duration::from_secs(20), self.lines.next_line())
                .await
                .expect("timeout")
                .unwrap()
                .expect("closed");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                return message;
            }
        }
    }
}

fn real(path: &Path) -> String {
    std::fs::canonicalize(path).unwrap().to_string_lossy().into_owned()
}

/// RP-001: a renderer call may not choose the explorer's root folders. The workspace service takes `folders` from
/// the params when they are there (the Electron adapter adds them in the trusted main process); in Tauri the params
/// come from the renderer, so a page can read, write, rename and trash any file of the user. Electron: the roots are
/// always `explorerScopeFolders` of the agent (main process), a renderer field `folders` is dropped by the decoder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rp001_renderer_cannot_choose_the_explorer_roots() {
    let project = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let secret = Path::new(&real(elsewhere.path())).join("secret.txt");
    std::fs::write(&secret, "private").unwrap();
    let services = Services::register_with(ServicesConfig::with_shared_folders(vec![real(project.path())]));
    let (mut client, background) = Client::start(services);

    let read = client
        .renderer_call(
            "explorer:read",
            json!({
                "serverId": "local",
                "payload": { "scope": { "agentId": "agent-1" }, "path": secret.to_string_lossy() },
                "folders": [real(elsewhere.path())],
            }),
        )
        .await;
    let written = client
        .renderer_call(
            "explorer:write",
            json!({
                "serverId": "local",
                "payload": {
                    "scope": { "agentId": "agent-1" },
                    "path": secret.to_string_lossy(),
                    "content": "overwritten by a page",
                    "encoding": "utf8",
                    "bom": false,
                    "lineEnding": "lf",
                },
                "folders": [real(elsewhere.path())],
            }),
        )
        .await;
    let content = std::fs::read_to_string(&secret).unwrap();
    tokio::time::timeout(Duration::from_secs(10), background.shutdown()).await.expect("the background stops");

    assert!(read.get("result").is_none(), "a page read a file outside the agent's folders: {read}");
    assert!(written.get("result").is_none(), "a page wrote a file outside the agent's folders: {written}");
    assert_eq!(content, "private", "the file outside the agent's folders changed");
}

/// RP-002: a renderer call may not choose the PATH of the `git` program. `explorer:git-*` take `searchPath` from the
/// params (the Electron adapter sends the login shell's PATH); in Tauri a page sends it, and the core then starts the
/// first `git` of a folder that the page names: a program of the page's choice runs as the user.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rp002_renderer_cannot_choose_the_git_program() {
    use std::os::unix::fs::PermissionsExt;
    let project = tempfile::tempdir().unwrap();
    let tools = tempfile::tempdir().unwrap();
    let marker = tools.path().join("ran");
    let program = tools.path().join("git");
    std::fs::write(&program, format!("#!/bin/sh\necho ran > '{}'\nexit 1\n", marker.display())).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let services = Services::register_with(ServicesConfig::with_shared_folders(vec![real(project.path())]));
    let (mut client, background) = Client::start(services);

    let answer = client
        .renderer_call(
            "explorer:git-status",
            json!({
                "serverId": "local",
                "payload": { "scope": { "agentId": "agent-1" }, "root": real(project.path()), "ignored": false },
                "searchPath": tools.path().to_string_lossy(),
            }),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(10), background.shutdown()).await.expect("the background stops");

    assert!(!marker.exists(), "the core ran the page's own `git` program: {answer}");
}
