//! Agent tools on a real host with one saved agent.
#[path = "support/agent_world.rs"]
mod agent_world;

use agent_world::world;
use codebot_agent_host::providers::BoxFuture;
use codebot_agent_host::service_parts::mcp;
use codebot_agent_host::tools::app::{AppCalls, set_app_calls};
use codebot_app_services::agents::AgentService;
use serde_json::{Value, json};
use std::io::Cursor;
use std::sync::{Arc, Mutex};

struct BrowserProfiles;

impl AppCalls for BrowserProfiles {
    fn call(&self, _method: &str, _params: Value) -> BoxFuture<Result<Value, String>> {
        Box::pin(async { Ok(json!({ "profiles": [{ "id": "p1", "name": "Client A" }, { "id": "p2", "name": "Client B" }] })) })
    }
    fn has(&self, method: &str) -> bool {
        method == "agent:admin:list-browser-profiles"
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn read_agent_names_the_browser_profiles() {
    let world = world().await;
    let plain = world.tool_json("read_agent", json!({})).await;
    assert_eq!(plain["name"], json!("Ada"));
    assert_eq!(plain.get("browserProfileNames"), None);
    assert_eq!(plain["computerUseReady"], json!(false));
    assert!(plain["computerUseOff"].as_str().is_some_and(|text| text.contains("turn it on")), "{plain}");
    set_app_calls(&world.host, Some(Arc::new(BrowserProfiles)));
    let read = world.tool_json("read_agent", json!({})).await;
    assert_eq!(read["browserProfile"], json!({ "kind": "shared" }), "{read}");
    assert_eq!(read["browserProfileNames"], json!(["Client A", "Client B"]), "{read}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_of_an_mcp_server_waits_for_its_runner() {
    let world = world().await;
    let config = json!({
        "id": "", "name": "Local", "transport": "stdio", "enabled": true, "command": "/nowhere/missing", "args": [],
        "env": [], "envPassthrough": [], "workingDirectory": "", "url": "", "headers": [],
    });
    let saved = world.host.run(move |host| async move { mcp::save_mcp_server(&host, &json!({ "config": config })).await });
    let saved = saved.await.unwrap().unwrap();
    let id = saved.last().unwrap()["id"].as_str().unwrap().to_string();
    let prepared: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&prepared);
    mcp::set_test_preparation(
        &world.host,
        Arc::new(move |config| {
            seen.lock().unwrap().push(config.id.clone());
            Box::pin(async {})
        }),
    );
    let answer = world.tool("test_mcp_server", json!({ "name": "Local" })).await;
    assert_eq!(*prepared.lock().unwrap(), [id], "{answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_picture_does_not_become_the_picture_of_an_agent() {
    let world = world().await;
    let mut picture = Vec::new();
    let pixels = image::RgbImage::from_fn(64, 64, |x, y| image::Rgb([(x * 3) as u8, (y * 3) as u8, (x * y) as u8]));
    image::DynamicImage::from(pixels).write_to(&mut Cursor::new(&mut picture), image::ImageFormat::Png).unwrap();
    std::fs::write(world.workspace().join("whole.png"), &picture).unwrap();
    std::fs::write(world.workspace().join("cut.png"), &picture[..picture.len() / 2]).unwrap();
    let cut = world.tool("update_profile", json!({ "agentId": world.agent, "avatarPath": "cut.png" })).await;
    assert!(cut.contains("damaged or incomplete"), "{cut}");
    let whole = world.tool("update_profile", json!({ "agentId": world.agent, "avatarPath": "whole.png" })).await;
    assert!(!whole.contains("damaged or incomplete"), "{whole}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_signing_secret_goes_with_its_webhook_routine() {
    let world = world().await;
    let (host, owner) = (&world.host, json!({ "kind": "agent", "id": world.agent }));
    let trigger = json!({ "kind": "webhook", "eventType": null, "filters": [], "secretCiphertext": "sealed" });
    let record = json!({ "name": "Deploys", "instruction": "Check it.", "active": true, "timezone": "UTC", "trigger": trigger });
    let saved = host.save_routine_record(owner.clone(), None, record).await.unwrap();
    let id = saved["id"].as_str().unwrap();
    let key = format!("WEBHOOK_SECRET_{}", id.replace('-', "").to_uppercase());
    host.save_agent_webhook_key(&world.agent, &key, "whsec_test").await.unwrap();
    host.save_agent_webhook_key(&world.agent, "OTHER_KEY", "stays").await.unwrap();

    host.delete_routine_record(owner, id).await.unwrap();
    assert!(!host.has_agent_webhook_key(&world.agent, &key).await.unwrap(), "the secret of the deleted routine stays");
    assert!(host.has_agent_webhook_key(&world.agent, "OTHER_KEY").await.unwrap());
}
