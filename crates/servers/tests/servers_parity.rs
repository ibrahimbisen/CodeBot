//! Replays the answers of the Electron code of the group `servers` (`ipc/team-handlers.ts` over
//! `RemoteServerManager`), recorded against a fake host by `tests/ts/record-srv1.ts` (`tests/fixtures/servers.json`),
//! against [`codebot_servers::rpc`] and the Rust manager over the same fake host: each result or error (text and
//! reference), the requests that reached the host (method, path, body, CodeBot and authorization headers), the
//! `changed` events of the manager, the calls of the local host and the server list file after each step.
//!
//! To record again, from the repository root: `TZ=UTC ~/Developer/heavy-lock.sh ~/.bun/bin/bun --preload
//! ./crates/servers/tests/ts/srv1b-electron-stub.ts crates/servers/tests/ts/record-srv1.ts` (a temporary folder only).
use async_trait::async_trait;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use codebot_app_services::{AppServices, CentralAuth, HostService, ServiceError};
use codebot_servers::error::{Failure, Outcome};
use codebot_servers::invite::{InviteOptions, InvitePayload, create_invite_url};
use codebot_servers::manager::{ManagerConfig, RemoteServerManager};
use codebot_servers::rpc;
use codebot_servers::store::TokenCipher;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};

/// As in the recorder: the event socket's request waits, so that a step's own answer comes before the socket's
/// failure; each step then waits for the background work.
const EVENTS_DELAY_MS: u64 = 100;
const SETTLE_MS: u64 = 160;

fn fixture() -> Value {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/servers.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn hex(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap()).collect()
}

fn base64url(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The fake host: the recorded routes, the signing identity, and the requests it saw.
struct FakeHost {
    routes: Map<String, Value>,
    overrides: Mutex<Map<String, Value>>,
    requests: Mutex<Vec<Value>>,
    key: Ed25519KeyPair,
    public_key_pem: String,
    server_id: String,
    fingerprint: String,
}

async fn serve(State(host): State<Arc<FakeHost>>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let path = uri.path().to_string();
    let search = uri.query().map(|query| format!("?{query}")).unwrap_or_default();
    let mut recorded = Map::new();
    let mut names: Vec<String> = headers
        .keys()
        .map(|name| name.as_str().to_ascii_lowercase())
        .filter(|name| name == "authorization" || name == "content-type" || name.starts_with("codebot-"))
        .collect();
    names.sort();
    names.dedup();
    for name in names {
        let value = headers.get_all(name.as_str()).iter().filter_map(|value| value.to_str().ok()).collect::<Vec<_>>().join(", ");
        recorded.insert(name, json!(value));
    }
    let query = if path == "/v1/identity" { "?challenge={challenge}".to_string() } else { search.clone() };
    let body_value = if body.is_empty() { Value::Null } else { serde_json::from_slice(&body).unwrap_or(Value::Null) };
    host.requests.lock().unwrap().push(json!({
        "method": method.as_str(),
        "path": format!("{path}{query}"),
        "body": body_value,
        "headers": Value::Object(recorded),
    }));
    if path == "/v1/identity" {
        let challenge = uri
            .query()
            .and_then(|query| url::form_urlencoded::parse(query.as_bytes()).find(|(key, _)| key == "challenge"))
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        let signature = host.key.sign(challenge.as_bytes());
        return axum::Json(json!({
            "serverId": host.server_id,
            "publicKey": host.public_key_pem,
            "serverName": "Fake Host",
            "fingerprint": host.fingerprint,
            "enabledOnLaunch": true,
            "challenge": challenge,
            "signature": base64url(signature.as_ref()),
            "logoVersion": null,
        }))
        .into_response();
    }
    if path == "/v1/events" {
        tokio::time::sleep(std::time::Duration::from_millis(EVENTS_DELAY_MS)).await;
    }
    let key = format!("{} {path}{search}", method.as_str());
    let route = host.overrides.lock().unwrap().get(&key).cloned().or_else(|| host.routes.get(&key).cloned());
    let Some(route) = route else {
        return (StatusCode::NOT_FOUND, axum::Json(json!({ "error": "Not found." })))
            .into_response();
    };
    let status = StatusCode::from_u16(route["status"].as_u64().unwrap() as u16).unwrap();
    if status == StatusCode::NO_CONTENT {
        return status.into_response();
    }
    (status, axum::Json(route["body"].clone())).into_response()
}

struct SealedCipher;

impl TokenCipher for SealedCipher {
    fn encrypt(&self, value: &str) -> Outcome<Vec<u8>> {
        Ok(format!("sealed:{value}").into_bytes())
    }

    fn decrypt(&self, value: &[u8]) -> Outcome<String> {
        let text = String::from_utf8(value.to_vec()).map_err(|error| Failure::plain(error.to_string()))?;
        Ok(text.strip_prefix("sealed:").unwrap_or(&text).to_string())
    }
}

struct FakeAccount;

#[async_trait]
impl CentralAuth for FakeAccount {
    async fn get_signed_in_user(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "id": "u-1", "email": " Olive@Example.COM " }))
    }

    async fn create_team_auth_ticket(&self, server_id: &str) -> Result<String, ServiceError> {
        Ok(format!("ticket-{server_id}"))
    }

    async fn pending_owner_transfer(&self, host_id: &str) -> Result<Value, ServiceError> {
        Ok(json!({ "hostId": host_id, "pending": null }))
    }

    async fn start_owner_transfer(&self, host_id: &str, email: &str) -> Result<Value, ServiceError> {
        Ok(json!({ "hostId": host_id, "email": email }))
    }

    async fn cancel_owner_transfer(&self, _host_id: &str) -> Result<(), ServiceError> {
        Ok(())
    }
}

struct FakeHostService {
    status: Value,
    calls: Arc<Mutex<Vec<Value>>>,
}

impl FakeHostService {
    fn call(&self, value: Value) {
        self.calls.lock().unwrap().push(value);
    }
}

#[async_trait]
impl HostService for FakeHostService {
    async fn get_status(&self) -> Result<Value, ServiceError> {
        Ok(self.status.clone())
    }

    async fn get_presence(&self) -> Result<Value, ServiceError> {
        self.call(json!({ "op": "getPresence" }));
        Ok(json!({ "serverId": "local", "members": [], "updatedAt": "2026-01-04T00:00:00.000Z" }))
    }

    async fn set_typing(&self, input: Value) -> Result<(), ServiceError> {
        self.call(json!({ "op": "setTyping", "input": input }));
        Ok(())
    }

    async fn list_direct_threads(&self) -> Result<Value, ServiceError> {
        self.call(json!({ "op": "listDirectThreads" }));
        Ok(json!([]))
    }

    async fn read_direct_conversation(&self, member_id: &str) -> Result<Value, ServiceError> {
        self.call(json!({ "op": "readDirectConversation", "memberId": member_id }));
        Ok(json!({ "local": true }))
    }

    async fn read_direct_conversation_page(
        &self,
        member_id: &str,
        anchor: Value,
        limit: u32,
    ) -> Result<Value, ServiceError> {
        self.call(json!({ "op": "readDirectConversationPage", "memberId": member_id, "anchor": anchor, "limit": limit }));
        Ok(json!({ "local": true }))
    }

    async fn send_direct_message(&self, input: Value) -> Result<Value, ServiceError> {
        self.call(json!({ "op": "sendDirectMessage", "input": input }));
        Ok(json!({ "local": true }))
    }

    async fn mark_direct_read(&self, input: Value) -> Result<Value, ServiceError> {
        self.call(json!({ "op": "markDirectRead", "input": input }));
        Ok(json!({ "local": true }))
    }

    async fn set_direct_typing(&self, input: Value) -> Result<(), ServiceError> {
        self.call(json!({ "op": "setDirectTyping", "input": input }));
        Ok(())
    }
}

#[derive(Default)]
struct HostWithMembers(std::sync::atomic::AtomicBool);

#[async_trait]
impl HostService for HostWithMembers {
    async fn refresh_members(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    async fn team_members(&self) -> Vec<Value> {
        assert!(self.0.load(std::sync::atomic::Ordering::Relaxed), "a person who took an invitation now is not in the list");
        vec![
            json!({ "id": "m1", "username": "ada@example.test", "email": "ada@example.test", "name": "Ada", "avatarUrl": null, "role": "owner", "disabled": false }),
            json!({ "id": "m2", "username": "bob@example.test", "email": "bob@example.test", "name": " ", "avatarUrl": "https://a.test/b.png", "role": "member", "disabled": false }),
            json!({ "id": "m3", "username": "cy@example.test", "email": "cy@example.test", "name": "Cy", "avatarUrl": null, "role": "member", "disabled": true }),
        ]
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_chat_of_this_computer_can_take_its_members() {
    let folder = tempfile::tempdir().unwrap();
    let services = AppServices::default();
    services.install_account(Arc::new(FakeAccount));
    services.install_host(Arc::new(HostWithMembers::default()));
    let file = folder.path().join("codebot-remote-servers-v1.json");
    let manager = RemoteServerManager::new(ManagerConfig::new(file, Arc::new(SealedCipher), services));
    manager.initialize().await.unwrap();
    let people = rpc::handle(&manager, "servers:list-people", &json!("local")).await.unwrap();
    let bob = json!({ "memberId": "m2", "name": "bob@example.test", "avatarUrl": "https://a.test/b.png" });
    assert_eq!(people, json!([{ "memberId": "m1", "name": "Ada" }, bob]));
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_window_hears_that_the_server_list_was_damaged() {
    let list = |version: u32| {
        json!({ "version": version, "activeServerId": "local", "servers": [{
            "id": "studio", "name": "Studio", "apiUrl": "https://studio.example.test", "fingerprint": "f", "username": "ada",
            "encryptedToken": "dG9rZW4=", "role": "member"
        }] })
        .to_string()
    };
    let start = |text: Option<String>, good_copy: Option<String>| async move {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("codebot-remote-servers-v1.json");
        if let Some(text) = text {
            std::fs::write(&file, text).unwrap();
        }
        if let Some(text) = good_copy {
            std::fs::write(folder.path().join("codebot-remote-servers-v1.json.last-good"), text).unwrap();
        }
        let manager = RemoteServerManager::new(ManagerConfig::new(file, Arc::new(SealedCipher), AppServices::default()));
        let started = manager.initialize().await.is_ok();
        let problem = rpc::handle(&manager, "servers:list-problem", &Value::Null).await.unwrap();
        let shown: Vec<String> = manager.list().iter().map(|server| server["id"].as_str().unwrap().to_string()).collect();
        let kept = problem["file"].as_str().map(|path| path.replace(folder.path().to_str().unwrap(), ""));
        (started, problem["kind"].clone(), shown, kept.unwrap_or_default().split(".corrupt-").next().unwrap().to_string())
    };
    let (both, own) = (vec!["local".to_string(), "studio".to_string()], vec!["local".to_string()]);
    let name = "/codebot-remote-servers-v1.json".to_string();
    assert_eq!(start(Some(list(3)), None).await, (true, Value::Null, both.clone(), String::new()));
    assert_eq!(start(None, None).await, (true, Value::Null, own.clone(), String::new()));
    assert_eq!(start(Some("{".into()), Some(list(3))).await, (true, json!("restored"), both.clone(), name.clone()));
    assert_eq!(start(None, Some(list(3))).await, (true, json!("restored"), both, String::new()));
    assert_eq!(start(Some("{".into()), None).await, (true, json!("lost"), own.clone(), name.clone()));
    assert_eq!(start(Some(list(4)), Some(list(3))).await, (false, json!("newer"), own, name));
}

fn outcome(result: Result<Value, codebot_bridge::protocol::RpcError>, api: &str) -> Value {
    match result {
        Ok(value) => json!({ "result": replace_api(&value, api) }),
        Err(error) => {
            let reference = error.data.as_ref().and_then(|data| data.get("reference")).cloned().unwrap_or(Value::Null);
            json!({ "error": { "message": error.message.replace(api, "{api}"), "reference": reference } })
        }
    }
}

fn replace_api(value: &Value, api: &str) -> Value {
    serde_json::from_str(&serde_json::to_string(value).unwrap().replace(api, "{api}")).unwrap()
}

/// Starts the fake host of the fixture. Returns it with its address, the invite options and an invite.
async fn start_host(fixture: &Value) -> (Arc<FakeHost>, String, InviteOptions, String) {
    let seed = hex(fixture["seedHex"].as_str().unwrap());
    let key = Ed25519KeyPair::from_seed_unchecked(&seed).unwrap();
    let public_key_pem = fixture["publicKeyPem"].as_str().unwrap().to_string();
    let server_id = fixture["serverId"].as_str().unwrap().to_string();
    let fingerprint = codebot_servers::client::fingerprint(&public_key_pem);
    assert!(!key.public_key().as_ref().is_empty());
    let host = Arc::new(FakeHost {
        routes: fixture["routes"].as_object().unwrap().clone(),
        overrides: Mutex::new(Map::new()),
        requests: Mutex::new(Vec::new()),
        key,
        public_key_pem,
        server_id: server_id.clone(),
        fingerprint: fingerprint.clone(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let app = axum::Router::new().fallback(serve).with_state(Arc::clone(&host));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let invite_options = InviteOptions { allow_local_development_api_url: true, self_hosted_api_origin: None };
    let invite = create_invite_url(
        &InvitePayload {
            api_url: format!("{api}/"),
            server_id: server_id.clone(),
            fingerprint,
            token: fixture["inviteToken"].as_str().unwrap().to_string(),
        },
        &invite_options,
    )
    .unwrap();
    (host, api, invite_options, invite)
}

fn without_attention_reads(requests: &mut Value, expected: &Value) {
    let asked = |path: &Value| expected.as_array().is_some_and(|list| list.iter().any(|entry| entry["path"] == *path));
    let read = ["/v1/agent-notification-levels", "/v1/agents", "/v1/agents/conversation-reads", "/v1/channels"];
    if let Some(list) = requests.as_array_mut() {
        list.retain(|entry| asked(&entry["path"]) || !read.iter().any(|path| entry["path"] == *path));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_servers_channels_answer_as_electron() {
    let fixture = fixture();
    let (host, api, invite_options, invite) = start_host(&fixture).await;

    let mut failures = Vec::new();
    for scenario in fixture["scenarios"].as_array().unwrap() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("codebot-remote-servers-v1.json");
        let services = AppServices::default();
        let host_calls = Arc::new(Mutex::new(Vec::new()));
        services.install_account(Arc::new(FakeAccount));
        services.install_host(Arc::new(FakeHostService {
            status: fixture["hostStatus"].clone(),
            calls: Arc::clone(&host_calls),
        }));
        let mut config = ManagerConfig::new(file.clone(), Arc::new(SealedCipher), services.clone());
        config.app_version = Some("1.2.3".into());
        config.invites = invite_options.clone();
        let manager = RemoteServerManager::new(config);
        let events = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&events);
        manager
            .hub()
            .subscribe(move |name, args| {
                if name == "changed" {
                    recorded.lock().unwrap().push(args[0].clone());
                }
            })
            .keep();
        manager.initialize().await.unwrap();
        let name = scenario["name"].as_str().unwrap();
        for (index, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            host.requests.lock().unwrap().clear();
            host_calls.lock().unwrap().clear();
            events.lock().unwrap().clear();
            *host.overrides.lock().unwrap() = step.get("host").and_then(Value::as_object).cloned().unwrap_or_default();
            let payload: Value =
                serde_json::from_str(&serde_json::to_string(&step["payload"]).unwrap().replace("{invite}", &invite))
                    .unwrap();
            let channel = step["channel"].as_str().unwrap();
            let got = outcome(rpc::handle(&manager, channel, &payload).await, &api);
            tokio::time::sleep(std::time::Duration::from_millis(SETTLE_MS)).await;
            let mut requests = replace_api(&Value::Array(host.requests.lock().unwrap().clone()), &api);
            without_attention_reads(&mut requests, &step["requests"]);
            let changed = replace_api(&Value::Array(events.lock().unwrap().clone()), &api);
            let calls = Value::Array(host_calls.lock().unwrap().clone());
            let written = std::fs::read_to_string(&file)
                .ok()
                .map(|text| replace_api(&serde_json::from_str(&text).unwrap(), &api))
                .unwrap_or(Value::Null);
            for (part, actual) in
                [("outcome", got), ("requests", requests), ("events", changed), ("hostCalls", calls), ("file", written)]
            {
                if step[part] != actual {
                    failures.push(format!(
                        "{name} #{index} {channel} {part}\n  expected {}\n  actual   {}",
                        step[part], actual
                    ));
                }
            }
        }
        manager.stop().await;
    }
    assert!(failures.is_empty(), "{} differences:\n{}", failures.len(), failures.join("\n"));
}

/// "Leave server" on a host that cannot remove the member still ends the session, and takes the server off the list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leaving_a_server_that_refuses_it_ends_the_session() {
    let fixture = fixture();
    let (host, _api, invite_options, invite) = start_host(&fixture).await;
    let folder = tempfile::tempdir().unwrap();
    let services = AppServices::default();
    services.install_account(Arc::new(FakeAccount));
    let mut config = ManagerConfig::new(folder.path().join("servers.json"), Arc::new(SealedCipher), services);
    config.app_version = Some("1.2.3".into());
    config.invites = invite_options;
    let manager = RemoteServerManager::new(config);
    manager.initialize().await.unwrap();
    let steps = fixture["scenarios"].as_array().unwrap().iter().find(|scenario| scenario["name"] == "joined").unwrap();
    let join = steps["steps"].as_array().unwrap().iter().find(|step| step["channel"] == "servers:join").unwrap();
    let payload = serde_json::from_str(&join["payload"].to_string().replace("{invite}", &invite)).unwrap();
    rpc::handle(&manager, "servers:join", &payload).await.unwrap();
    assert!(manager.find(&host.server_id).is_some());
    assert!(manager.supports_capability(&host.server_id, "member-leave-v1"));

    host.requests.lock().unwrap().clear();
    let refused = json!({ "status": 403, "body": { "error": "Not allowed." } });
    host.overrides.lock().unwrap().insert("POST /v1/team/leave".into(), refused);
    rpc::handle(&manager, "servers:remove", &json!(host.server_id)).await.unwrap();

    let posts: Vec<String> = host
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["method"] == "POST")
        .map(|request| request["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(posts, ["/v1/team/leave", "/v1/auth/logout"]);
    assert!(manager.find(&host.server_id).is_none());
    manager.stop().await;
}
