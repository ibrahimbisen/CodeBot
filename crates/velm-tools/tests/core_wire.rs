//! The tools as the app reaches them: `velm:tools.*` through the core's real line protocol
//! (`codebot_bridge::server::serve`), registered beside the real velm-host, which runs the real velmd on a temporary
//! data folder (never the user's). Shows that the locator starts velmd when it is not running and follows it across a
//! restart (new token, maybe a new port).
//!
//! Needs feature `host`: `cargo test -p codebot-velm-tools --features host --test core_wire`. velmd comes from
//! `VELMD_BIN`, else `~/Developer/.cargo-target-velm/debug/velmd`; without it, or on a system Velm does not run on,
//! the test says why and passes.
//!
//! Its own binary with no test harness: it sets `CODEBOT_VELM` for the process before any thread exists.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use codebot_bridge::server::{Registry, ServerConfig, serve};
use codebot_velm_host::{Settings, Timing};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf};
use tokio_util::sync::CancellationToken;

fn velmd_binary() -> Option<PathBuf> {
    let path = match std::env::var_os("VELMD_BIN") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(std::env::var_os("HOME")?).join("Developer/.cargo-target-velm/debug/velmd"),
    };
    let help = Command::new(&path).arg("--help").stdin(Stdio::null()).output().ok()?;
    String::from_utf8_lossy(&help.stdout).contains("--sidecar").then_some(path)
}

struct Client {
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    write: WriteHalf<DuplexStream>,
    replies: HashMap<u64, Value>,
    /// Events that came while a call waited: `{event, payload}`.
    events: Vec<Value>,
    next_id: u64,
}

impl Client {
    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(60), self.lines.next_line())
            .await
            .expect("an answer within a minute")
            .unwrap()
            .expect("the core is still there");
        serde_json::from_str(&line).unwrap()
    }

    /// One request; events that come meanwhile are skipped.
    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let frame = format!("{}\n", json!({ "id": id, "method": method, "params": params }));
        self.write.write_all(frame.as_bytes()).await.unwrap();
        loop {
            if let Some(reply) = self.replies.remove(&id) {
                return reply;
            }
            let message = self.next().await;
            if let Some(other) = message.get("id").and_then(Value::as_u64) {
                self.replies.insert(other, message);
            } else if message.get("event").is_some() {
                self.events.push(message);
            }
        }
    }

    /// The first event called `name` (one that came during a call, or the next one to come).
    async fn event(&mut self, name: &str) -> Value {
        loop {
            if let Some(at) = self.events.iter().position(|e| e["event"] == name) {
                return self.events.remove(at);
            }
            let message = self.next().await;
            if let Some(other) = message.get("id").and_then(Value::as_u64) {
                self.replies.insert(other, message);
            } else if message.get("event").is_some() {
                self.events.push(message);
            }
        }
    }

    /// A tool's answer, which must be a success, as its JSON.
    async fn tool(&mut self, tool: &str, arguments: Value) -> Value {
        let reply = self.call("velm:tools.call", json!({ "tool": tool, "arguments": arguments })).await;
        let result = &reply["result"];
        assert_eq!(result["success"], true, "{tool}: {reply}");
        serde_json::from_str(result["contentItems"][0]["text"].as_str().unwrap()).unwrap()
    }
}

fn main() {
    if !codebot_velm_tools::flag::os_supported(std::env::consts::OS) {
        eprintln!("core_wire skipped: Velm runs on macOS and Windows only.");
        return;
    }
    let Some(velmd) = velmd_binary() else {
        eprintln!("core_wire skipped: no velmd with sidecar mode (build it: ~/Developer/velm-lock.sh cargo build -p velmd).");
        return;
    };
    // SAFETY: no other thread exists yet (this binary has no test harness, and the runtime starts below).
    unsafe { std::env::set_var(codebot_velm_tools::FLAG, "1") };
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    runtime.block_on(agent_tools_reach_the_velmd_that_velm_host_runs(velmd));
    println!("core_wire: ok");
}

async fn agent_tools_reach_the_velmd_that_velm_host_runs(velmd: PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let mut settings = Settings::from_vars(if cfg!(windows) { "windows" } else { "macos" }, &|_| None);
    settings.enabled = true;
    settings.data_dir_override = Some(dir.path().join("velm"));
    settings.velmd_override = Some(velmd);
    settings.home = None;
    settings.timing = Timing {
        health_interval: Duration::from_millis(500),
        flush_wait: Duration::from_millis(200),
        ..Timing::default()
    };

    let mut registry = Registry::with_builtin();
    let host = codebot_velm_host::rpc::register_with(&mut registry, settings);
    codebot_velm_tools::rpc::register(&mut registry, &host);
    let methods = registry.methods();
    for method in codebot_velm_tools::dispatch::METHODS {
        assert!(methods.iter().any(|m| m == method), "{method} is registered");
        assert!(!codebot_velm_host::RENDERER_METHODS.contains(method), "{method} is not a renderer method");
    }

    let (client_side, server_side) = tokio::io::duplex(1 << 20);
    let (read, write) = tokio::io::split(server_side);
    let server = tokio::spawn(serve(BufReader::new(read), write, registry, ServerConfig::default(), CancellationToken::new()));
    let (read, write) = tokio::io::split(client_side);
    let mut client =
        Client { lines: BufReader::new(read).lines(), write, replies: HashMap::new(), events: Vec::new(), next_id: 0 };
    assert_eq!(client.next().await["event"], "$/ready");

    let listed = client.call("velm:tools.list", Value::Null).await;
    assert_eq!(listed["result"]["enabled"], true, "{listed}");
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), codebot_velm_tools::TOOL_NAMES.len());

    // velmd is not running yet: the first tool call starts it through the host.
    assert_eq!(client.call("velm:status", Value::Null).await["result"]["state"], "stopped");
    let made = client.tool("velm_create_board", json!({ "title": "Wire test" })).await;
    let id = made["board"]["id"].as_str().unwrap().to_owned();
    let status = client.call("velm:status", Value::Null).await;
    assert_eq!(status["result"]["state"], "running", "{status}");
    let generation = status["result"]["generation"].clone();

    let added = client
        .tool("velm_add_items", json!({ "board": id, "items": [{ "type": "sticky", "text": "one" }, { "type": "text", "text": "two" }] }))
        .await;
    assert_eq!(added["added"].as_array().unwrap().len(), 2);
    // velm-host's own board list (what the Velm tab's library shows) sees the agent's board and its items.
    let boards = client.call("velm:list-boards", Value::Null).await;
    let row = boards["result"].as_array().unwrap().iter().find(|b| b["id"] == id.as_str()).cloned();
    assert_eq!(row.map(|b| b["items"].clone()), Some(json!(2)), "{boards}");

    // An agent shows the board: the app hears `velm:open-requested` (as from the Velm tab's own open), and a Velm tab
    // that starts later still finds it (`velm:take-pending-open`).
    let shown = client.tool("velm_open_board", json!({ "board": "Wire test" })).await;
    assert_eq!(shown["board"]["id"], id.as_str(), "{shown}");
    assert_eq!(shown["shown"], true);
    let asked = client.event("velm:open-requested").await;
    assert_eq!(asked["payload"], json!({ "id": id, "title": "Wire test" }));
    let pending = client.call("velm:take-pending-open", Value::Null).await;
    assert_eq!(pending["result"]["id"], id.as_str(), "{pending}");
    let missing = client.call("velm:tools.call", json!({ "tool": "velm_open_board", "arguments": { "board": "No such" } })).await;
    assert_eq!(missing["result"]["success"], false, "{missing}");

    // velmd's data folder is known to the tools: an export never writes into it.
    let refused = client
        .call(
            "velm:tools.call",
            json!({ "tool": "velm_export_board", "arguments": { "board": id, "format": "svg",
                "save_to": dir.path().join("velm").join("export.svg").display().to_string() } }),
        )
        .await;
    let text = refused["result"]["contentItems"][0]["text"].as_str().unwrap_or_default().to_owned();
    assert!(text.contains("where CodeBot writes no files"), "{refused}");

    // Mistakes: a call without a tool is refused by the method; an unknown tool is an answer the agent reads.
    let refused = client.call("velm:tools.call", json!({})).await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    let unknown = client.call("velm:tools.call", json!({ "tool": "velm_nope", "arguments": {} })).await;
    assert_eq!(unknown["result"]["success"], false, "{unknown}");

    // A restart gives velmd a new token (and maybe a port): the next call finds it again.
    let restarted = client.call("velm:restart", Value::Null).await;
    assert_eq!(restarted["result"]["state"], "running", "{restarted}");
    assert_ne!(restarted["result"]["generation"], generation);
    let read = client.tool("velm_read_board", json!({ "board": "Wire test" })).await;
    assert_eq!(read["items_total"], 2, "{read}");

    host.shutdown().await;
    server.abort();
}
