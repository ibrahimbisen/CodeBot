//! Bridge test (ignored by default, run it with the Chrome script `verify.cjs <extension> bridge`): starts a loopback host, writes its port and token to $BRIDGE_FILE,
//! waits for the extension presence, then calls the hub as an agent would and prints each answer.
#![allow(clippy::result_large_err)]

use std::sync::Arc;
use std::time::Duration;

use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_runtime::tools::net::browser::client::{ClientAgent, ClientBrowser};
use codebot_team::store::{SharedTeamStore, TeamStore};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn login(port: u16) -> Value {
    let body = json!({ "username": "owner", "password": "correct horse battery" }).to_string();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let head = format!(
        "POST /v1/auth/login HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nCodeBot-Protocol-Version: 10\r\nCodeBot-App-Version: 1.2.3\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();
    serde_json::from_str(text.split_once("\r\n\r\n").unwrap().1).unwrap()
}

fn show(label: &str, value: Result<codebot_runtime::tools::net::browser::client::ClientBrowserResult, codebot_runtime::tools::net::browser::client::ClientBrowserFailed>) {
    match value {
        Ok(result) => println!(
            "BRIDGE {label}: OK text={:?} image={} tab={}",
            result.text.as_deref().map(|t| t.chars().take(600).collect::<String>()),
            result.image.as_ref().map_or(0, String::len),
            result.tab.map(Value::Object).unwrap_or(Value::Null)
        ),
        Err(failure) => println!("BRIDGE {label}: FAIL code={:?} message={:?}", failure.code, failure.message),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn bridge() {
    let folder = tempfile::tempdir().unwrap();
    let mut store = TeamStore::open(folder.path().join("codebot-team-server-v2.json"));
    store.initialize().unwrap();
    store.configure("Bridge", "owner", "correct horse battery").unwrap();
    let api = LoopbackTeamApi::new(
        SharedTeamStore::new(store),
        Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
        Arc::new(NoBrowser),
        None,
        None,
    );
    api.install_routes(|_| {});
    let hub = Arc::clone(api.routes().client_browser());
    let port = api.start().await.unwrap().unwrap();
    let session = login(port).await;
    let token = session["sessionToken"].as_str().unwrap().to_string();
    let member = session["member"]["id"].as_str().unwrap().to_string();
    let file = std::env::var("BRIDGE_FILE").unwrap();
    std::fs::write(&file, json!({ "port": port, "token": token }).to_string()).unwrap();
    println!("BRIDGE ready port={port}");

    let mut chromes = None;
    for _ in 0..600 {
        if let Some(found) = hub.tabs(&member) {
            chromes = Some(found);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let chromes = chromes.expect("a presence from the extension");
    println!("BRIDGE presence chromes={} tabs={}", chromes.len(), Value::from(chromes[0].tabs.iter().cloned().map(Value::Object).collect::<Vec<_>>()));
    let chrome = chromes[0].chrome.clone();
    let tab = chromes[0]
        .tabs
        .iter()
        .find(|tab| tab["url"].as_str().is_some_and(|url| url.contains("8765/index.html")))
        .map(|tab| tab["id"].as_str().unwrap().to_string())
        .expect("the test tab");
    let agent = ClientAgent { id: "agent-1".into(), name: "Bridge agent".into() };
    let call = |command: Value| {
        let hub = Arc::clone(&hub);
        let member = member.clone();
        let chrome = chrome.clone();
        let agent = agent.clone();
        async move { hub.call(&member, &chrome, &agent, &command).await }
    };
    show("snapshot", call(json!({ "kind": "snapshot", "tabId": tab })).await);
    show("click text", call(json!({ "kind": "click", "tabId": tab, "target": { "text": "First button" } })).await);
    show("click ref e1", call(json!({ "kind": "click", "tabId": tab, "target": { "ref": "e1" } })).await);
    show("click frame button (same-origin frame)", call(json!({ "kind": "click", "tabId": tab, "target": { "text": "Frame button" } })).await);
    show("type", call(json!({ "kind": "type", "tabId": tab, "target": { "css": "#name" }, "text": "Bridge", "submit": false })).await);
    show("press bad key", call(json!({ "kind": "press", "tabId": tab, "key": "Hyper+Q" })).await);
    show("wait_for ms", call(json!({ "kind": "wait_for", "tabId": tab, "ms": 10 })).await);
    show("screenshot", call(json!({ "kind": "screenshot", "tabId": tab })).await);
    show("javascript url (hub refuses)", call(json!({ "kind": "open", "url": "javascript:alert(1)" })).await);
    show("bad tab id", call(json!({ "kind": "snapshot", "tabId": "999999" })).await);
    show("unknown chrome", hub.call(&member, "zzzzzz", &agent, &json!({ "kind": "snapshot", "tabId": tab })).await);
    show("open (ask)", call(json!({ "kind": "open", "url": "http://127.0.0.1:8767/other.html" })).await);
    // Wait so the harness can stop sharing; then a call is not shared.
    tokio::time::sleep(Duration::from_secs(4)).await;
    println!("BRIDGE after stop tabs={:?}", hub.tabs(&member).map(|c| c.len()));
    show("after sharing off", call(json!({ "kind": "snapshot", "tabId": tab })).await);
    api.stop().await.unwrap();
}
