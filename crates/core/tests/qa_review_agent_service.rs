//! REVIEW-PORT checks of the TAURI rows that use the agent service (`services.agents()`). The bugs are in
//! `69bec9a41:docs/rust-migration/status/review-port.md`.
use codebot_bridge::server::{ServerConfig, serve};
use codebot_core::{Services, ServicesConfig};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf};
use tokio_util::sync::CancellationToken;

struct Client {
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    write: WriteHalf<DuplexStream>,
    next: u64,
}

impl Client {
    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let request = json!({ "id": self.next, "method": method, "params": params });
        self.write.write_all(format!("{request}\n").as_bytes()).await.unwrap();
        loop {
            let line = tokio::time::timeout(Duration::from_secs(20), self.lines.next_line()).await.unwrap().unwrap().unwrap();
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == self.next {
                return message;
            }
        }
    }
}

/// RP-016: the app core installs no agent service. `AppServices::install_agents` is called only by tests
/// (`crates/agent-host/src/service.rs` documents that "the core installs the host", but no core code does). So every
/// TAURI row that uses `services.agents()` gets the not-ready defaults: `list_agents` is `[]`, and every change
/// (`create_project_agent`, `create_agent_profile`, `update_agent`, ...) fails with "CodeBot is not ready.".
/// Electron: `projects:create-agent` makes the agent and gives the project detail with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rp016_a_project_agent_can_be_made() {
    codebot_core::channels::use_test_keys(None);
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let config = ServicesConfig::with_shared_folders(vec![])
        .with_user_data(data.path().to_path_buf())
        .with_app_events(Arc::new(|_: String, _: Value| {}));
    let services = Services::register_with(config);
    let background = services.background.clone();
    let (client, server_side) = tokio::io::duplex(1 << 20);
    let (sr, sw) = tokio::io::split(server_side);
    tokio::spawn(serve(BufReader::new(sr), sw, services.registry, ServerConfig::default(), CancellationToken::new()));
    let (cr, write) = tokio::io::split(client);
    let mut client = Client { lines: BufReader::new(cr).lines(), write, next: 0 };

    let main_folder = folder.path().to_string_lossy().into_owned();
    let created = client
        .call("projects:create", json!({ "serverId": "local", "payload": { "name": "Review", "mainFolder": main_folder } }))
        .await;
    let project_id = created["result"]["project"]["id"].as_str().map(str::to_owned);
    let agent = match &project_id {
        Some(project_id) => {
            let payload = json!({ "projectId": project_id, "name": "Ada", "role": "Writer" });
            client.call("projects:create-agent", json!({ "serverId": "local", "payload": payload })).await
        }
        None => Value::Null,
    };
    tokio::time::timeout(Duration::from_secs(10), background.shutdown()).await.expect("the background stops");
    assert!(project_id.is_some(), "the project was not made: {created}");
    assert!(agent.get("error").is_none(), "projects:create-agent failed: {agent}");
    let names: Vec<&str> =
        agent["result"]["agents"].as_array().into_iter().flatten().filter_map(|agent| agent["name"].as_str()).collect();
    assert!(names.contains(&"Ada"), "{agent}");
}
