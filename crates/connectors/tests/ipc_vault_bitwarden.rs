mod common;

use codebot_bridge::server::Registry;
use codebot_connectors::{Connectors, ConnectorsConfig, FOR_ANOTHER_COMPUTER, RENDERER_EVENTS, RENDERER_METHODS};
use codebot_services::ServiceError;
use codebot_services::bitwarden::BwCli;
use codebot_services::bw_cli::{CliFinder, CliRunner};
use codebot_services::bw_host::HostParts;
use common::{Client, FakeEffects, scoped, use_test_keys};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

struct MissingCli;

impl CliFinder for MissingCli {
    fn find(&self, _search_login_shell: bool) -> Result<BwCli, ServiceError> {
        Err(ServiceError::failed(codebot_connectors::text::text("error.connector.bitwardenCliMissing")))
    }
}

struct NoRuns;

impl CliRunner for NoRuns {
    fn run(
        &self,
        _executable: &str,
        _args: &[String],
        _extra: &std::collections::BTreeMap<String, String>,
        _abort: &codebot_services::bw_cli::Abort,
        _warn: codebot_services::bw_cli::Warn<'_>,
    ) -> Result<String, codebot_services::bitwarden::RunError> {
        panic!("no CLI may run in this test")
    }
}

async fn start(folder: &std::path::Path) -> (Arc<Connectors>, Arc<FakeEffects>, Client) {
    use_test_keys();
    let mut config = ConnectorsConfig::new(folder.to_path_buf());
    config.bitwarden_parts = Some(HostParts {
        runner: Arc::new(NoRuns),
        finder: Arc::new(MissingCli),
        installer: None,
        idle: Duration::from_secs(3600),
        now_ms: Arc::new(|| 1_700_000_000_000.0),
    });
    let connectors = Connectors::new(config);
    connectors.start().await;
    let effects = Arc::new(FakeEffects::default());
    connectors.set_effects(effects.clone());
    let mut registry = Registry::new();
    codebot_connectors::register(&mut registry, &connectors);
    (connectors, effects, Client::start(registry))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_listed_channel_is_registered() {
    let folder = tempfile::tempdir().unwrap();
    use_test_keys();
    let connectors = Connectors::new(ConnectorsConfig::new(folder.path().to_path_buf()));
    let mut registry = Registry::new();
    codebot_connectors::register(&mut registry, &connectors);
    let mut listed: Vec<String> = RENDERER_METHODS.iter().chain(&FOR_ANOTHER_COMPUTER).map(|name| (*name).to_owned()).collect();
    listed.sort();
    assert_eq!(registry.methods(), listed);
    for event in RENDERER_EVENTS {
        assert!(event.ends_with(":changed"), "{event}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vault_channels_answer_like_electron() {
    let folder = tempfile::tempdir().unwrap();
    let (_connectors, effects, mut client) = start(folder.path()).await;
    let listed = client.call("vault:list", Value::Null).await;
    assert_eq!(listed.ok(), &json!({ "status": "ready", "items": [], "agentScope": true }));
    let saved = client
        .call("vault:save", json!({ "kind": "login", "id": null, "website": "a.test", "username": "u", "notes": "", "password": "secret-pw" }))
        .await;
    assert_eq!(saved.event_names(), vec!["vault:changed"]);
    assert_eq!(saved.events[0].1, *saved.ok());
    let id = saved.ok()["items"][0]["id"].as_str().unwrap().to_owned();
    let stored = std::fs::read_to_string(folder.path().join("codebot-vault-v1.json")).unwrap();
    assert!(stored.starts_with("{\"version\":1,\"record\":\"") && stored.ends_with("\"}\n"));
    assert!(!stored.contains("secret-pw"));

    let copied = client.call("vault:copy", json!({ "id": id, "field": "password" })).await;
    assert_eq!(copied.ok(), &Value::Null);
    assert_eq!(effects.clipboard.lock().unwrap().as_slice(), ["secret-pw".to_owned()]);
    let revealed = client.call("vault:host-reveal", scoped(json!({ "id": id, "field": "password" }))).await;
    assert_eq!(revealed.ok(), &json!("secret-pw"));
    let remote = client.call("vault:host-list", json!({ "serverId": "team-1" })).await;
    assert_eq!(remote.message(), codebot_connectors::text::text("error.team.vaultUnsupported"));
    let invalid = client.call("vault:host-list", json!("local")).await;
    assert_eq!(invalid.message(), "Invalid agent request.");
    let missing_server = client.call("vault:host-delete", json!({ "payload": id })).await;
    assert_eq!(missing_server.message(), "serverId is required.");

    assert_eq!(client.call("vault:import-csv", Value::Null).await.ok(), &Value::Null);
    let choice = effects.choices.lock().unwrap()[0].clone();
    assert_eq!(choice.title, "Choose a password export");
    assert_eq!(choice.filter_name, "CSV files");
    assert_eq!(choice.extensions, vec!["csv".to_owned()]);

    let csv = folder.path().join("export.csv");
    std::fs::write(&csv, "url,username,password\nb.test,bea,pw2\nc.test,,  \n").unwrap();
    *effects.answer.lock().unwrap() = Some(csv.clone());
    let imported = client.call("vault:host-import-csv", scoped(Value::Null)).await;
    assert_eq!(imported.ok()["imported"], 1);
    assert_eq!(imported.ok()["skipped"], 1);
    assert_eq!(imported.event_names(), vec!["vault:changed"]);

    *effects.answer.lock().unwrap() = Some(folder.path().to_path_buf());
    assert_eq!(client.call("vault:import-csv", Value::Null).await.message(), "This file is not a password export in CSV format.");
    let large = folder.path().join("large.csv");
    std::fs::File::create(&large).unwrap().set_len(4 * 1024 * 1024 + 1).unwrap();
    *effects.answer.lock().unwrap() = Some(large);
    assert_eq!(client.call("vault:import-csv", Value::Null).await.message(), "The CSV file is too large.");
    let gone = folder.path().join("gone.csv");
    *effects.answer.lock().unwrap() = Some(gone.clone());
    let missing = client.call("vault:import-csv", Value::Null).await;
    assert_eq!(missing.message(), format!("ENOENT: no such file or directory, stat '{}'", gone.display()));
    assert_eq!(missing.reference(), Some("errno/ENOENT"));

    let codes = client.call("vault:host-codes", scoped(Value::Null)).await;
    assert_eq!(codes.ok(), &json!({ "codes": [] }));
    let deleted = client.call("vault:delete", json!(id)).await;
    assert_eq!(deleted.event_names(), vec!["vault:changed"]);
    assert_eq!(client.call("vault:delete", json!("  ")).await.message(), "id is required.");
    let reset = client.call("vault:host-reset", scoped(Value::Null)).await;
    assert_eq!(reset.ok(), &json!({ "status": "ready", "items": [], "agentScope": true }));
    assert_eq!(reset.event_names(), vec!["vault:changed"]);
    assert!(!folder.path().join("codebot-vault-v1.json").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn effects_that_are_not_ready_fail_with_the_app_text() {
    let folder = tempfile::tempdir().unwrap();
    use_test_keys();
    let connectors = Connectors::new(ConnectorsConfig::new(folder.path().to_path_buf()));
    connectors.start().await;
    let mut registry = Registry::new();
    codebot_connectors::register(&mut registry, &connectors);
    let mut client = Client::start(registry);
    assert_eq!(client.call("vault:import-csv", Value::Null).await.message(), "CodeBot is not ready.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bitwarden_channels_answer_like_electron() {
    let folder = tempfile::tempdir().unwrap();
    let (_connectors, _effects, mut client) = start(folder.path()).await;
    let idle = json!({ "connected": false, "connecting": false, "serverUrl": null, "error": null });
    assert_eq!(client.call("bitwarden-connector:status", Value::Null).await.ok(), &idle);
    assert_eq!(client.call("bitwarden-connector:host-status", scoped(Value::Null)).await.ok(), &idle);
    assert_eq!(client.call("bitwarden-connector:connect", json!(" ")).await.message(), "sessionKey is required.");
    assert_eq!(client.call("bitwarden-connector:connect", json!("k".repeat(4097))).await.message(), "sessionKey is too long.");
    let missing = client.call("bitwarden-connector:connect", json!("session-key")).await;
    assert_eq!(missing.message(), codebot_connectors::text::text("error.connector.bitwardenCliMissing"));
    assert_eq!(missing.event_names(), vec!["bitwarden-connector:changed", "bitwarden-connector:changed"]);
    assert!(missing.events.iter().all(|(_, status)| *status == idle));
    for (input, message) in [
        (json!(null), "Invalid Bitwarden connect input."),
        (json!({}), "serverUrl is required."),
        (json!({ "serverUrl": "x".repeat(2049) }), "serverUrl is too long."),
        (json!({ "serverUrl": "https://vault.test", "clientId": " " }), "clientId is required."),
        (json!({ "serverUrl": "https://vault.test", "clientId": "id", "clientSecret": "s".repeat(257) }), "clientSecret is too long."),
        (json!({ "serverUrl": "https://vault.test", "clientId": "id", "clientSecret": "s" }), "masterPassword is required."),
    ] {
        assert_eq!(client.call("bitwarden-connector:host-connect", scoped(input)).await.message(), message);
    }
    let disconnected = client.call("bitwarden-connector:host-disconnect", scoped(Value::Null)).await;
    assert_eq!(disconnected.ok(), &idle);
    assert_eq!(disconnected.event_names(), vec!["bitwarden-connector:changed", "bitwarden-connector:changed"]);
}
