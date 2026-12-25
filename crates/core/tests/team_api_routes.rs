//! The route groups of the Rust Team API (`codebot_host::api_routes`) over the app's Rust services
//! (`channels::host::team_api_routes`) answer as the TS `TeamApiServer` with the same services: the recordings of
//! `crates/host/tools/record-team-api-<group>.ts` (`crates/host/tests/fixtures/team-api-<group>.json`), each replayed on
//! a new team (the recorder's owner and one member invitation) and fresh data. Owner SRV3.
use std::sync::Arc;

use codebot_connectors::cipher::SecretCipher;
use codebot_connectors::events::Events;
use codebot_connectors::vault::service::VaultService;
use codebot_connectors::vault::store::VaultStore;
use codebot_core::channels::host::team_api_routes::{HostIdentityRoutes, HostSettingsRoutes, VaultRoutes};
use codebot_host::api_routes::RouteServices;
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_services::ServiceError;
use codebot_team::auth::TeamRole;
use codebot_host_admin::{HostAdmin, HostAdminConfig};
use codebot_team::store::{SharedTeamStore, TeamStore};
use regex::Regex;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The cipher of the recorder (`enc:` and the reversed bytes).
struct TestCipher;

impl SecretCipher for TestCipher {
    fn can_persist(&self) -> bool {
        true
    }
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, ServiceError> {
        let mut bytes = plain.as_bytes().to_vec();
        bytes.reverse();
        Ok([b"enc:".to_vec(), bytes].concat())
    }
    fn decrypt(&self, sealed: &[u8]) -> Result<String, ServiceError> {
        let rest = sealed.strip_prefix(b"enc:").ok_or_else(|| ServiceError::failed("Cannot decrypt."))?;
        let mut bytes = rest.to_vec();
        bytes.reverse();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

async fn send(port: u16, method: &str, target: &str, headers: &[(String, String)], body: Option<&str>) -> Answer {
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
    let mut lines = head.split("\r\n");
    let status = lines.next().and_then(|line| line.split(' ').nth(1)).and_then(|code| code.parse().ok()).expect("status");
    let headers = lines
        .filter_map(|line| line.split_once(": "))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.to_string()))
        .collect();
    Answer { status, headers, body: body.to_string() }
}

/// The placeholders of the recorder: named values, then UUIDs, times, session tokens and two-step codes.
fn normalize(values: &[(String, String)], text: &str) -> String {
    let mut out = text.to_string();
    for (name, value) in values {
        out = out.replace(value.as_str(), name);
    }
    for (pattern, replacement) in [
        (r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", "<uuid>"),
        (r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z", "<time>"),
        (r#""sessionToken":"[A-Za-z0-9_-]+""#, r#""sessionToken":"<session>""#),
        (r#""code":"\d+""#, r#""code":"<code>""#),
        (r#""remainingMs":\d+"#, r#""remainingMs":"<remainingMs>""#),
    ] {
        out = Regex::new(pattern).expect("a pattern").replace_all(&out, replacement).into_owned();
    }
    out
}

fn fill(values: &[(String, String)], text: &str) -> String {
    values.iter().fold(text.to_string(), |out, (name, value)| out.replace(name.as_str(), value))
}

/// The id of the first item of `kind` in a state answer that has no name yet (`itemId` of the recorder).
fn item_id(values: &[(String, String)], body: &str, kind: &str) -> Option<String> {
    let state: Value = serde_json::from_str(body).ok()?;
    state["items"].as_array()?.iter().find_map(|item| {
        let id = item["id"].as_str()?;
        (item["kind"] == kind && !values.iter().any(|(_, value)| value == id)).then(|| id.to_string())
    })
}

/// The placeholder a step names from its answer: `(entry name, item kind, placeholder)` (`itemId` of the recorder).
type Names = &'static [(&'static str, &'static str, &'static str)];

/// Replays `fixture` on a server with the route services `install` sets (in `folder`), and fails with every answer
/// that differs.
async fn replay(fixture: &str, folder: &std::path::Path, names: Names, install: impl FnOnce(&RouteServices)) {
    let fixture: Value = serde_json::from_str(fixture).expect("a recording");
    let mut store = TeamStore::open(folder.join("codebot-team-server-v2.json"));
    store.initialize().expect("initialize");
    let owner = &fixture["owner"];
    store
        .configure("Test Server", owner["username"].as_str().unwrap(), owner["password"].as_str().unwrap())
        .expect("configure");
    let invite = store.create_invite(TeamRole::Member, None, false).expect("an invitation");
    let api = LoopbackTeamApi::new(
        SharedTeamStore::new(store),
        Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
        Arc::new(NoBrowser),
        fixture["appVersion"].as_str().map(str::to_string),
        None,
    );
    api.install_routes(install);
    let port = api.start().await.expect("start").expect("a port");
    let mut values = vec![("<invite>".to_string(), invite.token)];
    let mut differences = Vec::new();
    let entries = fixture["entries"].as_array().expect("entries");
    for entry in entries {
        let name = entry["name"].as_str().unwrap_or_default();
        let headers: Vec<(String, String)> = entry["headers"]
            .as_object()
            .expect("headers")
            .iter()
            .map(|(key, value)| (key.clone(), fill(&values, value.as_str().unwrap_or_default())))
            .collect();
        let body = entry.get("body").and_then(Value::as_str).map(|text| fill(&values, text));
        let target = fill(&values, entry["target"].as_str().unwrap_or("/"));
        let answer = send(port, entry["method"].as_str().unwrap_or("GET"), &target, &headers, body.as_deref()).await;
        let json = || serde_json::from_str::<Value>(&answer.body).unwrap_or(Value::Null);
        match name {
            "sign in" => values.push(("<token>".into(), json()["sessionToken"].as_str().expect("a token").into())),
            "join" => values.push(("<memberToken>".into(), json()["sessionToken"].as_str().expect("a token").into())),
            _ => {}
        }
        for (step, kind, placeholder) in names {
            if name == *step
                && let Some(id) = item_id(&values, &answer.body, kind)
            {
                values.push(((*placeholder).into(), id));
            }
        }
        let expected_status = entry["status"].as_u64().unwrap_or_default();
        if u64::from(answer.status) != expected_status {
            differences.push(format!("{name}: status {} (TS {expected_status}): {}", answer.status, answer.body));
            continue;
        }
        for (header, value) in entry["responseHeaders"].as_object().expect("response headers") {
            let actual = answer.headers.iter().find(|(name, _)| name == header).map(|(_, value)| value.as_str());
            if actual != value.as_str() {
                differences.push(format!("{name}: header {header} {actual:?} (TS {value})"));
            }
        }
        let actual = normalize(&values, &answer.body);
        let expected = entry["responseBody"].as_str().unwrap_or_default();
        if actual != expected {
            differences.push(format!("{name}:\n  rust {actual}\n  ts   {expected}"));
        }
    }
    api.stop().await.expect("stop");
    assert!(differences.is_empty(), "{} of {} answers differ:\n{}", differences.len(), entries.len(), differences.join("\n"));
}

/// `route-vault.ts` and `route-vault-import.ts` over the Rust `VaultService` (an empty vault, the recorder's cipher).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_vault_routes_answer_as_the_typescript_recording() {
    let folder = tempfile::tempdir().expect("a folder");
    let cipher: Arc<dyn SecretCipher> = Arc::new(TestCipher);
    let vault = VaultService::new(
        VaultStore::new(folder.path().join("codebot-vault-v1.json"), Arc::clone(&cipher)),
        cipher,
        Arc::new(Events::recording()),
    );
    vault.load_async().await;
    let names: Names =
        &[("save a login", "login", "<login>"), ("save a card", "card", "<card>"), ("save an API key", "apiKey", "<apiKey>")];
    replay(include_str!("../../host/tests/fixtures/team-api-vault.json"), folder.path(), names, |routes| {
        routes.set_vault(Arc::new(VaultRoutes(vault)));
        for capability in ["vault-v1", "vault-v2", "vault-v3", "vault-v4", "vault-import-v1"] {
            assert!(routes.served_capabilities().contains(capability), "advertises {capability}");
        }
    })
    .await;
}

/// The host settings routes over the Rust host admin services (fresh data, no account, not a local server child).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_host_settings_routes_answer_as_the_typescript_recording() {
    let folder = tempfile::tempdir().expect("a folder");
    std::fs::create_dir_all(folder.path().join("user-data")).expect("the user data folder");
    let mut config = HostAdminConfig::new(folder.path().join("user-data"), Default::default());
    config.system_timezone = Some(Arc::new(|| "America/Chicago".to_owned()));
    let admin = Arc::new(HostAdmin::new(config));
    replay(include_str!("../../host/tests/fixtures/team-api-host-settings.json"), folder.path(), &[], |routes| {
        routes.set_host_settings(Arc::new(HostSettingsRoutes { admin, voice_model: false }));
        let served = routes.served_capabilities();
        for capability in ["host-timezone-v1", "host-personality-v1", "host-turn-limits-v1", "host-signal-home-v1"] {
            assert!(served.contains(capability), "advertises {capability}");
        }
        assert!(!served.contains("host-voice-model-v1"), "voiceModel only in a local server child");
    })
    .await;
}

/// The host of the identity recording: every change is taken, the server name "Busy server" fails.
struct RecordedHost;

#[async_trait::async_trait]
impl codebot_app_services::HostService for RecordedHost {
    async fn update_identity(&self, input: Value) -> Result<Value, codebot_app_services::ServiceError> {
        if input["serverName"] == "Busy server" {
            return Err(codebot_app_services::ServiceError::new("The host is busy."));
        }
        Ok(Value::Null)
    }
}

/// `route-host-admin.ts` over the IPC identity parser and a host like the recorder's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_host_identity_route_answers_as_the_typescript_recording() {
    let folder = tempfile::tempdir().expect("a folder");
    let services = codebot_app_services::AppServices::default();
    services.install_host(Arc::new(RecordedHost));
    replay(include_str!("../../host/tests/fixtures/team-api-host-identity.json"), folder.path(), &[], |routes| {
        routes.set_host_identity(Arc::new(HostIdentityRoutes(services)));
        assert!(routes.served_capabilities().contains("host-admin-v1"));
    })
    .await;
}
