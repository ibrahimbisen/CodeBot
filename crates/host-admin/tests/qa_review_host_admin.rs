//! REVIEW-PORT checks of the host admin channels as the Tauri core registers them today
//! (`crates/core/src/channels/host_admin.rs`: no provider credential store is installed, so `ProviderSecrets` is the
//! default `NoSecrets`). The bugs are in `69bec9a41:docs/rust-migration/status/review-port.md`.
use std::sync::Arc;

use codebot_app_services::AppServices;
use codebot_host_admin::{HostAdmin, HostAdminConfig};
use serde_json::{Value, json};

const FILE: &str = "codebot-provider-environment-v1.json";

fn listed(folder: &std::path::Path) -> Value {
    let text = std::fs::read_to_string(folder.join(FILE)).unwrap();
    let file: Value = serde_json::from_str(&text).unwrap();
    file["providers"]["claude"].clone()
}

/// RP-010: removing a sensitive provider variable must also delete its value from the provider credential store
/// (`codebot:provider-env:claude:API_TOKEN`), or not happen. Electron (`providerEnvironmentControl.set`): the file
/// is written, then `credentials.setSecrets([[name, null]])` deletes the value. The Tauri core installs no
/// `ProviderSecrets`. The default `NoSecrets::set_secrets` refuses a write ("not ready"), but it accepts a delete
/// and does nothing. So the update succeeds, the file forgets the variable, and the secret value stays in the
/// credential store with no name that points to it. Also, while no store is installed, `get` shows every sensitive
/// variable as `stored: false`, and every save that keeps one (`value: null`) is refused. So the only save the user
/// can make on that provider is one that removes the sensitive variables, and that save orphans their values.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rp010_removing_a_sensitive_variable_without_a_credential_store_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let before = json!({ "version": 1, "providers": { "claude": [{ "name": "API_TOKEN", "sensitive": true }] } });
    std::fs::write(folder.path().join(FILE), format!("{before}\n")).unwrap();
    let admin = Arc::new(HostAdmin::new(HostAdminConfig::new(folder.path(), AppServices::not_ready())));
    let shown = admin
        .call("host-admin:get-provider-environment", &json!({ "serverId": "local", "payload": "claude" }))
        .await
        .unwrap();
    assert_eq!(shown["variables"][0]["name"], "API_TOKEN", "{shown}");
    let params = json!({ "serverId": "local", "payload": { "provider": "claude", "variables": [] } });
    let answer = admin.call("host-admin:set-provider-environment", &params).await;
    assert!(answer.is_err(), "the delete of the secret value was reported as done: {answer:?}");
    assert_eq!(listed(folder.path()), before["providers"]["claude"], "the file forgot a variable whose value is still stored");
}

/// RP-011: turning "learn from browsing" off must delete the user's saved browsing steps
/// (`codebot-browsing-steps-v1.json`: the hosts and paths of the pages the user opened). Electron:
/// `browsingMemory.onChange(({ enabled }) => { if (!enabled) Effect.runFork(userBrowsing.clear()) })`, and `clear`
/// removes the file. The Tauri core installs no `UserBrowsing`, and the default `NoUserBrowsing::clear` does nothing.
/// So the answer says "off", but the browsing history stays on disk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rp011_turning_browsing_memory_off_deletes_the_saved_browsing_steps() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("codebot-browsing-memory-v1.json"), "{\"version\":1,\"enabled\":true}\n").unwrap();
    let steps = folder.path().join("codebot-browsing-steps-v1.json");
    std::fs::write(&steps, "{\"version\":1,\"steps\":[{\"kind\":\"page\",\"host\":\"example.com\",\"path\":\"/a\"}]}\n").unwrap();
    let admin = Arc::new(HostAdmin::new(HostAdminConfig::new(folder.path(), AppServices::not_ready())));
    let params = json!({ "serverId": "local", "payload": false });
    let answer = admin.call("host-admin:set-browsing-memory", &params).await.unwrap();
    assert_eq!(answer["enabled"], false, "{answer}");
    let mut waited = 0;
    while steps.exists() && waited < 20 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        waited += 1;
    }
    assert!(!steps.exists(), "the browsing steps stay on disk after browsing memory was turned off");
}
