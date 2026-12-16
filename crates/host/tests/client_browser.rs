//! The person's own Chrome through a real loopback socket (`api_routes/client_browser.rs`): the host advertises
//! `client-browser-v1`, takes the presence and the answers of the extension, and sends a command of an agent to the
//! event socket of the session that shares the Chrome. The messages are the ones of the CodeBot browser extension
//! (`client-browser-link.ts`): `POST /v1/client-browser/presence`, `POST /v1/client-browser/result`, and the event
//! `client-browser-command`.
#![allow(clippy::result_large_err)]

use std::sync::Arc;
use std::time::Duration;

use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_runtime::tools::net::browser::client::{ClientAgent, ClientBrowser, ClientFailureCode};
use codebot_team::store::{SharedTeamStore, TeamStore};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const OWNER: &str = "owner";
const PASSWORD: &str = "correct horse battery";
const CAPABILITY: &str = "client-browser-v1";

async fn send(port: u16, method: &str, target: &str, headers: &[(&str, &str)], body: Option<&str>) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let mut head = format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(body) = body {
        head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.expect("write head");
    if let Some(body) = body {
        stream.write_all(body.as_bytes()).await.expect("write body");
    }
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read");
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, body) = text.split_once("\r\n\r\n").expect("a head");
    let status = head.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("status");
    (status, body.to_string())
}

async fn post(port: u16, headers: &[(&str, &str)], path: &str, body: Value) -> (u16, String) {
    send(port, "POST", path, headers, Some(&body.to_string())).await
}

fn tab(id: &str) -> Value {
    json!({ "id": id, "url": "https://example.com/", "title": "Example", "active": true })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_command_reaches_the_extension_and_its_answer_comes_back() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut store = TeamStore::open(folder.path().join("codebot-team-server-v2.json"));
    store.initialize().expect("initialize");
    store.configure("Test Server", OWNER, PASSWORD).expect("configure");
    let api = LoopbackTeamApi::new(
        SharedTeamStore::new(store),
        Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
        Arc::new(NoBrowser),
        None,
        None,
    );
    api.install_routes(|_| {});
    let hub = Arc::clone(api.routes().client_browser());
    let port = api.start().await.expect("start").expect("a port");

    let login = json!({ "username": OWNER, "password": PASSWORD }).to_string();
    let base = [("CodeBot-Protocol-Version", "10"), ("CodeBot-App-Version", "1.2.3")];
    let (status, body) = send(port, "POST", "/v1/auth/login", &base, Some(&login)).await;
    assert_eq!(status, 200, "{body}");
    let session: Value = serde_json::from_str(&body).unwrap();
    let token = session["sessionToken"].as_str().unwrap().to_string();
    let member_id = session["member"]["id"].as_str().expect("a member id").to_string();
    let bearer = format!("Bearer {token}");
    let headers = [
        ("CodeBot-Protocol-Version", "10"),
        ("CodeBot-App-Version", "1.2.3"),
        ("CodeBot-Capabilities", CAPABILITY),
        ("Authorization", bearer.as_str()),
    ];
    let plain = [("CodeBot-Protocol-Version", "10"), ("CodeBot-App-Version", "1.2.3"), ("Authorization", bearer.as_str())];
    let presence = json!({ "sharing": true, "tabs": [tab("t1")] });

    // A client that does not name the capability gets the "update" answer, as a TS host without the hub.
    let (status, body) = send(port, "POST", "/v1/client-browser/presence", &plain, Some(&presence.to_string())).await;
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("does not support shared Chrome tabs"), "{body}");

    // The host serves the capability.
    assert!(api.routes().served_capabilities().contains(CAPABILITY));

    // The event socket of the extension: it declares the capability, as the peer of a remote client does.
    let mut request = format!("ws://127.0.0.1:{port}/v1/events").into_client_request().expect("a request");
    request.headers_mut().insert("Sec-WebSocket-Protocol", format!("codebot-team-v1, codebot-token.{token}").parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("the socket opens");
    let scope = json!({ "type": "agent-event-scope", "includeConversations": false, "capabilities": [CAPABILITY] });
    socket.send(Message::text(scope.to_string())).await.expect("the scope");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // The extension shares its tabs.
    let (status, body) = post(port, &headers, "/v1/client-browser/presence", presence.clone()).await;
    assert_eq!((status, body.trim()), (200, "{}"), "{body}");
    let chromes = hub.tabs(&member_id).expect("a shared Chrome");
    assert_eq!(chromes[0].tabs[0]["id"], json!("t1"));
    // A bad presence is refused.
    let (status, _) = post(port, &headers, "/v1/client-browser/presence", json!({ "sharing": true, "tabs": [{ "id": "bad id" }] })).await;
    assert_eq!(status, 400);

    // An agent calls a command; the extension gets it as an event.
    let chrome = chromes[0].chrome.clone();
    let caller = Arc::clone(&hub);
    let caller_member = member_id.clone();
    let call = tokio::spawn(async move {
        let agent = ClientAgent { id: "agent-1".into(), name: "Ada".into() };
        caller.call(&caller_member, &chrome, &agent, &json!({ "kind": "click", "tabId": "t1", "target": { "text": "Buy" } })).await
    });
    let event = loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), socket.next()).await.expect("an event in time").expect("a frame").expect("no error");
        if let Message::Text(text) = frame {
            let event: Value = serde_json::from_str(text.as_str()).expect("JSON");
            if event["type"] == json!("client-browser-command") {
                break event;
            }
        }
    };
    assert_eq!(event["agentName"], json!("Ada"));
    assert_eq!(event["command"], json!({ "kind": "click", "tabId": "t1", "target": { "text": "Buy" } }));
    let id = event["id"].as_str().expect("a command id").to_string();

    // An answer for a command that nobody waits for is 404; a bad answer is 400.
    let (status, _) = post(port, &headers, "/v1/client-browser/result", json!({ "id": "nope", "ok": false, "code": "failed", "error": "x" })).await;
    assert_eq!(status, 404);
    let (status, _) = post(port, &headers, "/v1/client-browser/result", json!({ "id": id, "ok": true })).await;
    assert_eq!(status, 400);
    // The real answer.
    let answer = json!({ "id": id, "ok": true, "result": { "text": "Clicked.", "image": null, "tab": tab("t1") } });
    let (status, body) = post(port, &headers, "/v1/client-browser/result", answer).await;
    assert_eq!((status, body.trim()), (200, "{}"), "{body}");
    let result = call.await.unwrap().expect("a result");
    assert_eq!(result.text.as_deref(), Some("Clicked."));
    assert_eq!(result.image, None);

    // When the person stops sharing, no Chrome is left and a command is not shared.
    let (status, _) = post(port, &headers, "/v1/client-browser/presence", json!({ "sharing": false, "tabs": [] })).await;
    assert_eq!(status, 200);
    assert!(hub.tabs(&member_id).is_none());

    // When the last event socket of the session closes, the presence ends.
    let (status, _) = post(port, &headers, "/v1/client-browser/presence", presence).await;
    assert_eq!(status, 200);
    assert!(hub.tabs(&member_id).is_some());
    socket.close(None).await.expect("close");
    drop(socket);
    let mut ended = false;
    for _ in 0..50 {
        if hub.tabs(&member_id).is_none() {
            ended = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ended, "the presence ends with the event socket");
    let failure = hub
        .call("nobody", "abcdef", &ClientAgent { id: "a".into(), name: "A".into() }, &json!({ "kind": "snapshot", "tabId": "t1" }))
        .await
        .expect_err("not shared");
    assert_eq!(failure.code, ClientFailureCode::NotShared);
    api.stop().await.expect("stop");
}
