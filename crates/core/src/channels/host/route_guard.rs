//! The client of joined servers asks the host for a Team API path that this host does not serve: the person on the other
//! computer gets "Route not found". The test asks the app's own host for each path that the client names.
use std::collections::{BTreeMap, BTreeSet};

use codebot_host::ports::TeamApi;
use regex::Regex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::capability_guard::{sources, test_context};

/// Paths, or the start of paths, that this host does not answer in a test, each with the reason.
const NOT_SERVED: &[(&str, &str)] = &[
    ("/v1/account", "a path of Stripe"),
    ("/v1/admin/connectors/", "the host does not have connectors-v1"),
    ("/v1/admin/host/audit", "the host does not have server-audit-v1"),
    ("/v1/admin/host/machine/", "the host does not have machine-resources-v1"),
    ("/v1/admin/password-managers/", "the host does not have password-managers-v1"),
    ("/v1/admin/sign-in-relay/provider/v2/", "the host does not have provider-sign-in-relay-v2"),
    ("/v1/admin/vault", "the start of the vault paths"),
    ("/v1/agent-import/", "the host does not have agent-import-v1"),
    ("/v1/agents/profile/", "the host does not have agent-profile-generation, and no window asks for it"),
    ("/v1/browser/", "the shell gives the host its browser; crates/host/tests/joined_browser.rs asks for each of these paths"),
    ("/v1/channels/guest-view", "only the door of the chat guests answers it"),
    ("/v1/client/focus", "the host does not have focus-use-v1"),
    ("/v1/customers", "a path of Stripe"),
    ("/v1/github/", "a path of the account service"),
    ("/v1/hermes-import/", "the host does not have hermes-import-v1"),
    ("/v1/instance-transfer", "the host does not have instance-transfer-v1"),
    ("/v1/invoices", "a path of Stripe"),
    ("/v1/live-voice/", "the host does not have live-voice-v1"),
    ("/v1/remote-screen", "the start of the session paths"),
    ("/v1/server/safe-mode", "only a server in safe mode answers it"),
    ("/v1/subscriptions", "a path of Stripe"),
    ("/v1/webhooks", "a path of the relay for events"),
];

const ENDS_THE_SESSION: &[&str] = &["/v1/auth/logout", "/v1/team/leave"];

/// The code that sends requests to joined servers.
const CLIENT_CODE: &[&str] = &[
    "crates/app-catalog/src/crm",
    "crates/app-catalog/src/custom_agents",
    "crates/app-catalog/src/import",
    "crates/app-catalog/src/leftover",
    "crates/connectors/src",
    "crates/core/src/agent_groups",
    "crates/core/src/channels",
    "crates/core/src/prefs",
    "crates/host-admin/src",
    "crates/host/src/events",
    "crates/instance-transfer/src",
    "crates/messaging-app/src",
    "crates/provider-admin/src",
    "crates/servers/src",
    "crates/voice/src",
    "crates/workflow-app/src",
    "crates/workspace-app/src",
];

async fn send(port: u16, method: &str, path: &str, headers: &str, body: &Value) -> (u16, String) {
    let body = if method == "GET" { String::new() } else { body.to_string() };
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n{headers}Content-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read");
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, body) = text.split_once("\r\n\r\n").expect("a head");
    (head.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("a status"), body.to_owned())
}

/// The paths that the client of joined servers names in its code, each with one of its files.
fn asked_for() -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    for folder in CLIENT_CODE {
        sources(folder, &[".rs"], &mut files);
    }
    files.retain(|file, _| !file.starts_with("crates/core/src/channels/host/") && !file.ends_with("tests.rs"));
    let path = Regex::new(r#""(/v1/[A-Za-z0-9/_-]+)""#).expect("a pattern");
    let mut paths = BTreeMap::new();
    for (file, text) in &files {
        for found in path.captures_iter(text.split("#[cfg(test)]\nmod tests").next().unwrap_or_default()) {
            if !ENDS_THE_SESSION.contains(&&found[1]) {
                paths.entry(found[1].to_owned()).or_insert_with(|| file.clone());
            }
        }
    }
    paths
}

/// The app's own host with its owner signed in at another computer.
struct Host {
    port: u16,
    headers: String,
    _context: crate::channels::Context,
    _folder: tempfile::TempDir,
}

async fn host() -> Host {
    let (context, folder) = test_context();
    let app = super::app_host(&context);
    app.team_api().store().lock().configure("Test Server", "owner", "correct horse battery").expect("configure");
    let port = app.team_api().start().await.expect("start").expect("a port");
    let version = "CodeBot-Protocol-Version: 10\r\nCodeBot-App-Version: 99.0.0\r\n";
    let account = json!({ "username": "owner", "password": "correct horse battery" });
    let (_, login) = send(port, "POST", "/v1/auth/login", version, &account).await;
    let token = serde_json::from_str::<Value>(&login).expect("a login")["sessionToken"].as_str().expect("a token").to_owned();
    let names = codebot_team::capabilities::registry().for_protocol(Some(10));
    let lists: String = codebot_team::support::capability_headers(Some(10), &names)
        .into_iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    let headers = format!("{version}Authorization: Bearer {token}\r\n{lists}");
    Host { port, headers, _context: context, _folder: folder }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owner_adds_a_folder_of_the_host_to_a_project_from_another_computer() {
    let host = host().await;
    let folders = tempfile::tempdir().expect("a folder");
    let path = |name: &str| {
        let folder = folders.path().canonicalize().expect("a path").join(name);
        std::fs::create_dir_all(&folder).expect("a folder");
        folder.to_string_lossy().into_owned()
    };
    let (main, more) = (path("main"), path("more"));
    let post = async |route: &str, input: Value| {
        let (status, body) = send(host.port, "POST", route, &host.headers, &json!({ "input": input })).await;
        (status, serde_json::from_str::<Value>(&body).unwrap_or(json!(body)))
    };
    let project = json!({ "name": "Garden", "mainFolder": main, "agents": [], "operationId": uuid::Uuid::new_v4().to_string() });
    let (status, made) = post("/v1/projects/create", project).await;
    assert_eq!(status, 200, "{made}");
    let (status, changed) = post("/v1/projects/folders/add", json!({ "projectId": made["project"]["id"], "path": more })).await;
    assert_eq!((status, &changed["detail"]["project"]["additionalFolders"]), (200, &json!([more])), "{changed}");
}

/// Without a codec the client refuses its own request, and the page shows only "Invalid Team protocol v1 HTTP request.".
#[test]
fn the_client_has_a_codec_for_each_administrator_path() {
    let paths = asked_for();
    let named = |path: &&String| path.starts_with("/v1/admin/") && !path.starts_with("/v1/admin/vault");
    assert!(paths.keys().filter(named).count() > 30);
    let missing: Vec<&String> = paths.keys().filter(named).filter(|path| codebot_team::side::team_side_route_codec(path).is_none()).collect();
    assert!(missing.is_empty(), "the client cannot ask for these paths: {missing:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_host_serves_each_path_that_a_client_asks_for() {
    let paths = asked_for();
    assert!(paths.len() > 30, "found only {} paths in the client", paths.len());
    let Host { port, headers, .. } = &host().await;
    let port = *port;

    let mut missing = Vec::new();
    let mut excused = BTreeSet::new();
    for (path, file) in &paths {
        let mut served = false;
        for method in ["POST", "GET", "PUT"] {
            let (status, body) = send(port, method, path, headers, &json!({})).await;
            assert_ne!(status, 401, "{path} ended the session: {body}");
            served |= status != 404 || !body.contains("Route not found");
        }
        let reason = NOT_SERVED.iter().find(|(start, _)| path.starts_with(start));
        match (served, reason) {
            (false, None) => missing.push(format!("{path} ({file})")),
            (false, Some((start, _))) => {
                excused.insert(*start);
            }
            (true, _) => {}
        }
    }
    assert!(missing.is_empty(), "the clients ask for these paths and the host does not serve them:\n{}", missing.join("\n"));
    let closed: Vec<&str> = NOT_SERVED.iter().map(|(start, _)| *start).filter(|start| !excused.contains(start)).collect();
    assert!(closed.is_empty(), "the host serves these paths now, or no client names them; remove them from the list: {closed:?}");
}
