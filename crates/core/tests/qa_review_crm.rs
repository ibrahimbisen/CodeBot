//! REVIEW-PORT checks of the CRM channels that the core answers for the Tauri shell (`channels/crm.rs`). The bugs are
//! in `69bec9a41:docs/rust-migration/status/review-port.md`.
use codebot_bridge::server::{ServerConfig, serve};
use codebot_core::{Services, ServicesConfig};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Events = Arc<Mutex<Vec<(String, Value)>>>;

fn crm_changed(events: &Events) -> bool {
    let expected = json!({ "serverId": "local", "event": { "type": "crm-changed" } });
    events.lock().unwrap().iter().any(|(name, payload)| name == "agent:event" && *payload == expected)
}

/// RP-009: a CRM change must reach the app windows as `agent:event` `{ serverId: "local", event: { type:
/// "crm-changed" } }`. Electron: `Crm.setSettings` (and `apply`, the source actions and the end of every Stripe sync)
/// calls `changed()`, which is `AgentService.notifyCrmChanged()`, and `forwardAgentEvent` sends it to the app windows;
/// the CRM page reloads on it (`crm-port.ts` `onChanged`). The Tauri core passes `services.agents().notify_crm_changed()`
/// as `changed`, and no agent service is installed in the app, so the call does nothing: the CRM page never sees the
/// end of a Stripe sync (it stays "syncing") or the 5-minute poll, and the other windows never reload.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rp009_a_crm_change_reaches_the_app_windows() {
    codebot_core::channels::use_test_keys(None);
    let data = tempfile::tempdir().unwrap();
    let events: Events = Arc::default();
    let sink = Arc::clone(&events);
    let config = ServicesConfig::with_shared_folders(vec![])
        .with_user_data(data.path().to_path_buf())
        .with_app_events(Arc::new(move |name: String, payload: Value| sink.lock().unwrap().push((name, payload))));
    let services = Services::register_with(config);
    let background = services.background.clone();
    let (client, server_side) = tokio::io::duplex(1 << 16);
    let (sr, sw) = tokio::io::split(server_side);
    tokio::spawn(serve(BufReader::new(sr), sw, services.registry, ServerConfig::default(), CancellationToken::new()));
    let (cr, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(cr).lines();
    // The app's renderer is connected: an agent channel call first, so the host keeps the connection for its events
    // (`AgentHost::remember`; without it the host sends to no window, as Electron with no window). Its answer does not
    // matter here.
    let connect = json!({ "id": 1, "method": "agent:get-sidebar-layout", "params": { "serverId": "local" } });
    write.write_all(format!("{connect}\n").as_bytes()).await.unwrap();
    let params = json!({ "serverId": "local", "payload": { "enabled": true } });
    let request = json!({ "id": 2, "method": "crm:set-settings", "params": params });
    write.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    // The event may come as an `agent:event` frame on this connection (the host's path) or through the app events
    // (`Context::emit`, the core's path): either counts.
    let mut answer = Value::Null;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline && !(answer != Value::Null && crm_changed(&events)) {
        let Ok(Ok(Some(line))) = tokio::time::timeout(Duration::from_millis(200), lines.next_line()).await else { continue };
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["id"] == 2 {
            answer = message;
        } else if let Some(name) = message["event"].as_str() {
            events.lock().unwrap().push((name.to_string(), message["payload"].clone()));
        }
    }
    tokio::time::timeout(Duration::from_secs(10), background.shutdown()).await.expect("the background stops");
    assert_eq!(answer["result"], json!({ "enabled": true }), "{answer}");
    assert!(crm_changed(&events), "no crm-changed reached the app windows; events: {:?}", events.lock().unwrap());
}
