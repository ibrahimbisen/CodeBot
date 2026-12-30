//! The CORE3 channels of the core (`channels::app`, `channels::storage`), with the answers of the Electron handlers
//! (`src/main/ipc/app-handlers.ts`, `storage-handlers.ts`).
use codebot_bridge::server::{ServerConfig, serve};
use codebot_core::{Services, ServicesConfig};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf};
use tokio_util::sync::CancellationToken;

struct App {
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    write: WriteHalf<DuplexStream>,
    next: u64,
    background: codebot_core::Background,
}

impl App {
    fn start(data: &Path) -> Self {
        codebot_core::channels::use_test_keys(None);
        let config = ServicesConfig::with_shared_folders(vec![]).with_user_data(data.to_path_buf());
        let services = Services::register_with(config);
        let background = services.background.clone();
        let (client, server_side) = tokio::io::duplex(1 << 20);
        let (read, write) = tokio::io::split(server_side);
        tokio::spawn(serve(
            BufReader::new(read),
            write,
            services.registry,
            ServerConfig::default(),
            CancellationToken::new(),
        ));
        let (read, write) = tokio::io::split(client);
        Self { lines: BufReader::new(read).lines(), write, next: 0, background }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let request = json!({ "id": self.next, "method": method, "params": params });
        self.write.write_all(format!("{request}\n").as_bytes()).await.unwrap();
        loop {
            let line =
                tokio::time::timeout(Duration::from_secs(20), self.lines.next_line()).await.unwrap().unwrap().unwrap();
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == self.next {
                return message;
            }
        }
    }

    async fn stop(self) {
        tokio::time::timeout(Duration::from_secs(10), self.background.shutdown()).await.expect("the background stops");
    }
}

/// `approvalAutomation.current()`: `readApprovalAutomation` of `src/main/approval-automation-store.ts`. No file:
/// `DEFAULT_APPROVAL_AUTOMATION_PREFERENCE`; a version 3 file as it is (without `version`), with the overrides of
/// known agents only (`current()` filters them by `knownAgentIds`: this app has no agent); a damaged file: deny all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_approval_automation_reads_the_store_as_electron_does() {
    let missing = tempfile::tempdir().unwrap();
    let mut app = App::start(missing.path());
    let answer = app.call("app:get-approval-automation", Value::Null).await;
    assert_eq!(answer["result"], json!({ "defaultAutoApprove": true, "autoApproveOverrides": {} }), "{answer}");
    app.stop().await;

    let saved = tempfile::tempdir().unwrap();
    let file = json!({ "version": 3, "defaultAutoApprove": false, "autoApproveOverrides": { "agent-1": true } });
    std::fs::write(saved.path().join("codebot-approval-automation-v3.json"), file.to_string()).unwrap();
    let mut app = App::start(saved.path());
    let answer = app.call("app:get-approval-automation", Value::Null).await;
    assert_eq!(answer["result"], json!({ "defaultAutoApprove": false, "autoApproveOverrides": {} }), "{answer}");
    app.stop().await;

    let damaged = tempfile::tempdir().unwrap();
    std::fs::write(damaged.path().join("codebot-approval-automation-v3.json"), "{ not json").unwrap();
    let mut app = App::start(damaged.path());
    let answer = app.call("app:get-approval-automation", Value::Null).await;
    assert_eq!(answer["result"], json!({ "defaultAutoApprove": false, "autoApproveOverrides": {} }), "{answer}");
    app.stop().await;
}

/// `storage:get-disk` (`scopedQueryHandler`): this computer reads the disk of the data folder (`diskSpace(userData)`);
/// a server without the storage capabilities answers `null`; a payload without a server fails as `agentScope` does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_disk_reads_the_disk_of_the_data_folder() {
    let data = tempfile::tempdir().unwrap();
    let mut app = App::start(data.path());
    let answer = app.call("storage:get-disk", json!({ "serverId": "local", "payload": null })).await;
    let free = answer["result"]["freeBytes"].as_u64().unwrap_or_else(|| panic!("{answer}"));
    let total = answer["result"]["totalBytes"].as_u64().unwrap_or_else(|| panic!("{answer}"));
    assert!(free <= total, "{answer}");
    assert_eq!(answer["result"].as_object().map(|disk| disk.len()), Some(2), "{answer}");

    let answer = app.call("storage:get-disk", json!({ "serverId": "server-1", "payload": null })).await;
    assert_eq!(answer["result"], Value::Null, "{answer}");

    let answer = app.call("storage:get-disk", json!({ "payload": null })).await;
    assert_eq!(answer["error"]["message"], "serverId is required.", "{answer}");
    app.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_use_of_this_computer_makes_the_whole_and_an_older_server_has_none() {
    let data = tempfile::tempdir().unwrap();
    let mut app = App::start(data.path());
    let answer = app.call("storage:get-computer-usage", json!({ "serverId": "local", "payload": null })).await;
    for part in ["cpu", "memory"] {
        let parts = answer["result"][part]["parts"].as_array().unwrap_or_else(|| panic!("{answer}"));
        assert_eq!(parts.iter().filter_map(|part| part["share"].as_u64()).sum::<u64>(), 10_000, "{answer}");
    }
    let answer = app.call("storage:get-computer-usage", json!({ "serverId": "server-1", "payload": null })).await;
    assert_eq!(answer["result"], Value::Null, "{answer}");
    app.stop().await;
}

/// `app:get-sent-message-stats`: `readSentMessageStats` of the main database; a new app has sent nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_sent_message_stats_reads_the_main_database() {
    let data = tempfile::tempdir().unwrap();
    let mut app = App::start(data.path());
    let answer = app.call("app:get-sent-message-stats", Value::Null).await;
    assert_eq!(answer["result"], json!({ "firstSentAt": null, "sentCount": 0 }), "{answer}");
    app.stop().await;
}

/// `storage:open-location`: an agent that does not exist is refused with Electron's text, and nothing opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_location_refuses_an_unknown_agent() {
    let data = tempfile::tempdir().unwrap();
    let mut app = App::start(data.path());
    let answer = app.call("storage:open-location", json!({ "agentId": "missing" })).await;
    assert_eq!(answer["error"]["message"], "The agent does not exist.", "{answer}");
    let answer = app.call("storage:open-location", json!({ "agentId": "" })).await;
    assert_eq!(answer["error"]["message"], "Invalid agent.", "{answer}");
    app.stop().await;
}
