//! REVIEW-PORT checks of the vault (`crates/connectors/src/vault`). The bugs are in
//! `69bec9a41:docs/rust-migration/status/review-port.md`.
mod common;

use codebot_bridge::server::Registry;
use codebot_connectors::{Connectors, ConnectorsConfig};
use codebot_services::ServiceError;
use codebot_services::bitwarden::BwCli;
use codebot_services::bw_cli::{CliFinder, CliRunner};
use codebot_services::bw_host::HostParts;
use common::{Client, FakeEffects, use_test_keys};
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

async fn start(folder: &std::path::Path) -> Client {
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
    connectors.set_effects(Arc::new(FakeEffects::default()));
    let mut registry = Registry::new();
    codebot_connectors::register(&mut registry, &connectors);
    Client::start(registry)
}

/// RP-017: Electron's `VaultService` gives every secret of the vault to the log and transcript redaction
/// (`registerSecrets(record)` of src/main/vault-service.ts: after `load()` and after every change; the passwords, the
/// two-step keys and their grouped forms, the card numbers with spaces and dashes, the API keys). The Rust
/// `VaultService` (`vault/service.rs` `load`, `update`) never calls `codebot_runtime::redaction` (`crate::redact`), so a
/// vault password that an agent, a tool output, a log line or an error text shows stays readable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rp017_saved_vault_secrets_are_redacted() {
    let folder = tempfile::tempdir().unwrap();
    let mut client = start(folder.path()).await;
    let password = "qa-review-vault-pw-7Hq2Lk";
    let saved = client
        .call(
            "vault:save",
            json!({ "kind": "login", "id": null, "website": "a.test", "username": "u", "notes": "", "password": password }),
        )
        .await;
    let _: &Value = saved.ok();
    let key = "qa-review-api-key-9Zx4Mw";
    let saved =
        client.call("vault:save", json!({ "kind": "apiKey", "id": null, "name": "QA_REVIEW_KEY", "key": key, "notes": "" })).await;
    let _: &Value = saved.ok();
    for secret in [password, key] {
        let shown = codebot_connectors::redact::redact_text(&format!("the page shows {secret} now"));
        assert!(!shown.contains(secret), "the vault secret is not redacted: {shown}");
    }
}
