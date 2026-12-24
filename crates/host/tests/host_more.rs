//! More host settings of another computer (`api_routes/host_more.rs`) through the Team API of a real loopback socket:
//! the capabilities are advertised, each route calls the `host-admin:*` channel with the IPC payload, a refused body
//! calls no channel, and the key rotation answers no key.
use std::sync::{Arc, Mutex};

use codebot_host::api_routes::ServiceFailure;
use codebot_host::api_routes::app_calls::TeamAppCalls;
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{BoxFuture, IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_team::store::{SharedTeamStore, TeamStore};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const OWNER: &str = "owner";
const PASSWORD: &str = "correct horse battery";

async fn send(port: u16, target: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let mut head = format!("POST {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n\r\n", body.len()));
    stream.write_all(head.as_bytes()).await.expect("write head");
    stream.write_all(body.as_bytes()).await.expect("write body");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read");
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, body) = text.split_once("\r\n\r\n").expect("a head");
    let status = head.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("status");
    (status, body.to_string())
}

type Calls = Mutex<Vec<(String, Value)>>;

#[derive(Default)]
struct App {
    calls: Calls,
}

impl TeamAppCalls for App {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        self.calls.lock().unwrap().push((channel.to_string(), payload.clone()));
        let answer = match channel {
            "host-admin:get-agent-memory-limit" => json!({ "limit": 8, "choices": [4, 8, 16] }),
            "host-admin:get-memory-review" => json!({ "interval": 0, "choices": [0, 5, 10] }),
            "host-admin:get-project-scaffold" => json!({ "templateFolder": "/a", "templateCopy": true, "fileMap": false }),
            "host-admin:rotate-host-key" => json!({ "publicKey": "must-not-leave" }),
            "shared:list-tables" => json!([{ "name": "orders", "ownerAgentId": null, "rowCount": 3 }]),
            "shared:delete-table" if payload["name"] == "gone" => {
                return Box::pin(async { Err(ServiceFailure::Failed("There is no table called gone.".into())) });
            }
            "host-admin:set-agent-memory-limit" => json!({ "limit": 16, "choices": [4, 8, 16] }),
            "host-admin:set-memory-review" => json!({ "interval": 5, "choices": [0, 5, 10] }),
            "host-admin:set-prompt-cache-ttl" => json!({ "ttl": "5m" }),
            "host-admin:set-claude-chrome" => json!({ "enabled": true }),
            "host-admin:set-claude-compact-window" => json!({ "tokens": null }),
            "host-admin:set-advanced-feature" => json!({ "routines": true, "channels": true, "marketplace": true, "chatApps": true, "computerUse": true, "remoteDesktop": true }),
            "host-admin:set-browser-tab-limit" => json!({ "limit": 5 }),
            "host-admin:set-project-scaffold" => json!({ "templateFolder": "/a", "templateCopy": false, "fileMap": false }),
            _ => Value::Null,
        };
        Box::pin(async move { Ok(answer) })
    }
    fn has(&self, _: &str) -> bool {
        true
    }
    fn member_projects_root(&self) -> BoxFuture<'_, Option<std::path::PathBuf>> {
        Box::pin(async { None })
    }
    fn project_call<'a>(&'a self, _: &'a str, _: Value, _: Option<String>, _: Option<Value>) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async { Ok(Value::Null) })
    }
}

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|_| panic!("JSON: {body}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_settings_of_another_computer_reach_the_local_channels() {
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
    let app = Arc::new(App::default());
    let installed = Arc::clone(&app);
    api.install_routes(move |routes| routes.set_app(installed));
    let served = api.served_capabilities();
    for capability in [
        "agent-memory-limit-v1",
        "memory-review-v1",
        "browsing-memory-v1",
        "prompt-cache-ttl-v1",
        "prompt-cache-ttl-pi-v1",
        "cache-expiry-compaction-v1",
        "claude-user-setup-v1",
        "claude-chrome-v1",
        "claude-compact-window-v1",
        "advanced-features-v1",
        "browser-switch-v1",
        "browser-tab-limit-v1",
        "project-scaffold-v1",
        "host-key-rotation-v1",
        "shared-tables-v1",
    ] {
        assert!(served.contains(capability), "advertises {capability}");
    }
    // These stay hidden: see the header of `host_more.rs`.
    assert!(!served.contains("agent-access-v1"));
    assert!(!served.contains("machine-resources-v1"));
    let port = api.start().await.expect("start").expect("a port");

    let login = json!({ "username": OWNER, "password": PASSWORD }).to_string();
    let base = [("CodeBot-Protocol-Version", "10"), ("CodeBot-App-Version", "1.2.3")];
    let (status, body) = send(port, "/v1/auth/login", &base, &login).await;
    assert_eq!(status, 200, "{body}");
    let bearer = format!("Bearer {}", parsed(&body)["sessionToken"].as_str().unwrap());
    let capabilities = served.iter().cloned().collect::<Vec<_>>().join(",");
    let headers = [
        ("CodeBot-Protocol-Version", "10"),
        ("CodeBot-App-Version", "1.2.3"),
        ("CodeBot-Capabilities", capabilities.as_str()),
        ("Authorization", bearer.as_str()),
    ];
    let post = |path: &'static str, body: Value| {
        let headers = headers;
        async move { send(port, path, &headers, &body.to_string()).await }
    };
    let last = |app: &App| app.calls.lock().unwrap().last().cloned().expect("a call");

    let (status, body) = post("/v1/admin/host/agent-memory-limit", json!({})).await;
    assert_eq!((status, parsed(&body)["limit"].clone()), (200, json!(8)));
    let (status, body) = post("/v1/admin/host/agent-memory-limit/update", json!({ "limit": 16 })).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(last(&app), ("host-admin:set-agent-memory-limit".to_string(), json!(16)));
    let before = app.calls.lock().unwrap().len();
    let (status, _) = post("/v1/admin/host/agent-memory-limit/update", json!({ "limit": 7 })).await;
    assert_eq!(status, 400);
    let (status, _) = post("/v1/admin/host/memory-review/update", json!({ "interval": "5" })).await;
    assert_eq!(status, 400);
    let (status, _) = post("/v1/admin/host/prompt-cache-ttl/update", json!({ "ttl": "2h" })).await;
    assert_eq!(status, 400);
    let (status, _) = post("/v1/host/browser-tab-limit/update", json!({ "limit": 3 })).await;
    assert_eq!(status, 404);
    let (status, _) = post("/v1/admin/host/browser-tab-limit/update", json!({ "limit": 21 })).await;
    assert_eq!(status, 400);
    // A refused body ran no channel that saves.
    let calls = app.calls.lock().unwrap();
    assert!(calls[before..].iter().all(|(channel, _)| channel.contains(":get-")), "{calls:?}");
    drop(calls);

    let (status, _) = post("/v1/admin/host/memory-review/update", json!({ "interval": 5 })).await;
    assert_eq!((status, last(&app)), (200, ("host-admin:set-memory-review".to_string(), json!(5))));
    let (status, _) = post("/v1/admin/host/prompt-cache-ttl/update", json!({ "ttl": "5m" })).await;
    assert_eq!((status, last(&app)), (200, ("host-admin:set-prompt-cache-ttl".to_string(), json!("5m"))));
    let (status, _) = post("/v1/admin/host/claude-chrome/update", json!({ "enabled": true })).await;
    assert_eq!((status, last(&app)), (200, ("host-admin:set-claude-chrome".to_string(), json!(true))));
    let (status, _) = post("/v1/admin/host/claude-compact-window/update", json!({ "tokens": null })).await;
    assert_eq!((status, last(&app)), (200, ("host-admin:set-claude-compact-window".to_string(), Value::Null)));
    let (status, _) =
        post("/v1/admin/host/advanced-features/update", json!({ "feature": "remoteDesktop", "enabled": true })).await;
    assert_eq!(
        (status, last(&app)),
        (200, ("host-admin:set-advanced-feature".to_string(), json!({ "feature": "remoteDesktop", "enabled": true })))
    );
    let (status, _) = post("/v1/admin/host/browser-tab-limit/update", json!({ "limit": 5 })).await;
    assert_eq!((status, last(&app)), (200, ("host-admin:set-browser-tab-limit".to_string(), json!(5))));
    let scaffold = json!({ "templateFolder": "/a", "templateCopy": false, "fileMap": false });
    let (status, body) = post("/v1/admin/host/project-scaffold/update", scaffold).await;
    assert_eq!(status, 200, "{body}");

    // The rotation answers no key.
    let (status, body) = post("/v1/admin/host/key/rotate", json!({})).await;
    assert_eq!((status, parsed(&body)), (200, json!({ "publicKey": "" })));
    assert_eq!(last(&app).0, "host-admin:rotate-host-key");
    assert!(!body.contains("must-not-leave"));

    let (status, body) = post("/v1/admin/shared-tables/list", json!({})).await;
    assert_eq!((status, parsed(&body)), (200, json!([{ "name": "orders", "ownerAgentId": null, "rowCount": 3 }])));
    let (status, body) = post("/v1/admin/shared-tables/delete", json!({ "name": "orders" })).await;
    assert_eq!((status, parsed(&body)), (200, json!({})));
    assert_eq!(last(&app), ("shared:delete-table".to_string(), json!({ "name": "orders" })));
    let (status, body) = post("/v1/admin/shared-tables/delete", json!({ "name": "gone" })).await;
    assert_eq!((status, parsed(&body)), (409, json!({ "error": "There is no table called gone." })));
}
