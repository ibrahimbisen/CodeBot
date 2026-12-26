//! The whole local side of the host, as the WebRTC link calls it: the Team API with a session of the owner, then the
//! screen socket, with a stand-in for the secure desktop. No account service and no network are used.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codebot_before_sign_in::screen::{SecureDesktop, SignInScreen};
use codebot_before_sign_in::serve::api;
use codebot_host::ports::TeamApi;
use codebot_host::remote_screen::{CapturedFrame, FrameSink, StreamGuard};
use codebot_lock_screen::before_sign_in::{Record, reduced_team};
use codebot_team::store::{MemoryIo, RemoteSessionInput, TeamStore, system_clock};
use codebot_team::auth::TeamRole;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[derive(Default)]
struct Desktop {
    inputs: Mutex<Vec<Value>>,
}

impl SecureDesktop for Desktop {
    fn frames(&self, _display_id: Option<&str>, sink: FrameSink) -> Result<StreamGuard, String> {
        sink.send(Some(Arc::new(CapturedFrame { width: 4, height: 4, jpeg: vec![0xFF, 0xD8, 7] }))).map_err(|error| error.to_string())?;
        Ok(Box::new(sink))
    }
    fn input(&self, input: &Value) -> Result<(), String> {
        self.inputs.lock().unwrap().push(input.clone());
        Ok(())
    }
    fn release(&self) {}
    fn attention(&self) -> Result<(), String> {
        self.inputs.lock().unwrap().push(json!("attention"));
        Ok(())
    }
}

fn record() -> Record {
    let memory = MemoryIo::new();
    let mut store = TeamStore::new(memory.clone(), system_clock);
    store.initialize().unwrap();
    let identity = store.configure("Test PC", "owner", "a long password 1234").unwrap();
    let file: Value = serde_json::from_str(&memory.text().unwrap()).unwrap();
    let team = reduced_team(&file, &identity.server_id).unwrap();
    Record { server_id: identity.server_id, machine_token: "token".into(), owner_user_id: "user".into(), team }
}

async fn http(port: u16, method: &str, path: &str, token: &str, webrtc_session: &str, body: &str) -> (u16, String) {
    let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCodeBot-Protocol-Version: 10\r\nCodeBot-App-Version: {}\r\nX-CodeBot-WebRTC-Session: {webrtc_session}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
        env!("CODEBOT_APP_VERSION"),
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    socket.read_to_string(&mut answer).await.unwrap();
    let status = answer.split(' ').nth(1).unwrap().parse().unwrap();
    (status, answer.split_once("\r\n\r\n").map(|(_, body)| body.to_string()).unwrap_or_default())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_sees_the_sign_in_screen_and_nothing_else_answers() {
    let desktop = Arc::new(Desktop::default());
    let record = record();
    let screen = Arc::new(SignInScreen { secure: Arc::clone(&desktop), computer: "PC".into() });
    let (store, api, _gateway) = api(&record, screen).unwrap();
    let port = api.start().await.unwrap().unwrap();
    let owner = store
        .lock()
        .open_remote_session(RemoteSessionInput { session_id: "s1".into(), membership_id: "m1".into(), user_id: "user".into(), role: TeamRole::Owner, expires_at: None })
        .unwrap();
    let token = owner.session_token;

    for path in ["/v1/agents", "/v1/team/members", "/v1/vault"] {
        assert_eq!(http(port, "GET", path, &token, "s1", "").await.0, 503, "{path}");
    }
    assert_eq!(http(port, "GET", "/v1/remote-screen/capabilities", &token, "s1", "").await.0, 200);
    assert_eq!(http(port, "POST", "/v1/remote-screen/sessions", "wrong", "s1", "{}").await.0, 401);

    let (status, body) = http(port, "POST", "/v1/remote-screen/sessions", &token, "s1", "{}").await;
    assert_eq!(status, 201, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"].as_str().unwrap().to_string();

    let mut request = format!("ws://127.0.0.1:{port}/v1/remote-screen/sessions/{id}/stream").into_client_request().unwrap();
    request.headers_mut().insert("X-CodeBot-WebRTC-Session", "s1".parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket.send(Message::text(json!({ "type": "hello", "input": 2, "pointer": true }).to_string())).await.unwrap();
    let picture = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(message)) = socket.next().await {
            if let Message::Binary(bytes) = message {
                return bytes.last().copied();
            }
        }
        None
    })
    .await
    .unwrap();
    assert_eq!(picture, Some(7), "the picture of the secure desktop");

    socket.send(Message::text(json!({ "type": "text", "text": "abc" }).to_string())).await.unwrap();
    socket.send(Message::text(json!({ "type": "clipboard", "text": "secret" }).to_string())).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while desktop.inputs.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(desktop.inputs.lock().unwrap()[0]["type"], "text");
    api.stop().await.unwrap();
}
