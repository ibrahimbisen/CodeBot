//! The Team API server of the host (`api_server.rs`) through a real loopback socket and raw HTTP/1.1, as
//! `scripts/team-api-routes-e2e.ts` drives the TS `TeamApiServer`: the start and stop, the headers and body of
//! `#json`, the protocol check, the public routes, sign in, the member routes, the 401/404/413 answers, the presence,
//! the refused upgrades, and the `/v1/events` socket (replayed against the TS recording).
// `HostError` mirrors the JS error fields (as the crate's own allow in `lib.rs`).
#![allow(clippy::result_large_err)]

use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::chat::{MainChatDb, TeamChatStore};
use codebot_host::ports::{IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_host::error::HostError;
use codebot_team::store::{CentralUser, SharedTeamStore, TeamStore};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const OWNER: &str = "owner";
const PASSWORD: &str = "correct horse battery";

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
    fn json(&self) -> Value {
        assert!(self.body.ends_with('\n'), "a JSON answer ends with a newline: {:?}", self.body);
        serde_json::from_str(&self.body).expect("a JSON body")
    }
}

async fn send(port: u16, method: &str, target: &str, headers: &[(&str, &str)], body: Option<&[u8]>) -> Answer {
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
        stream.write_all(body).await.expect("write body");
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

struct Setup {
    api: LoopbackTeamApi,
    store: SharedTeamStore,
    presence: Arc<Mutex<Vec<Value>>>,
    _folder: tempfile::TempDir,
}

fn setup(app_version: Option<&str>, configured: bool) -> Setup {
    let folder = tempfile::tempdir().expect("a folder");
    let mut store = TeamStore::open(folder.path().join("codebot-team-server-v2.json"));
    store.initialize().expect("initialize");
    if configured {
        store.configure("Test Server", OWNER, PASSWORD).expect("configure");
    }
    let store = SharedTeamStore::new(store);
    let presence = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&presence);
    let api = LoopbackTeamApi::new(
        store.clone(),
        Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
        Arc::new(NoBrowser),
        app_version.map(str::to_string),
        Some(Arc::new(move |snapshot: &Value| seen.lock().unwrap().push(snapshot.clone()))),
    );
    Setup { api, store, presence, _folder: folder }
}

async fn login(port: u16) -> String {
    let body = json!({ "username": OWNER, "password": PASSWORD }).to_string();
    let headers = [("CodeBot-Protocol-Version", "9"), ("CodeBot-App-Version", "1.2.3")];
    let answer = send(port, "POST", "/v1/auth/login", &headers, Some(body.as_bytes())).await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    answer.json()["sessionToken"].as_str().expect("a token").to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_listens_on_loopback_and_stops() {
    let setup = setup(None, true);
    assert_eq!(setup.api.port(), None);
    let port = setup.api.start().await.expect("start").expect("a port");
    assert_eq!(setup.api.port(), Some(port));
    // A second start keeps the same socket (`if (this.#server && this.#port) return this.#port`).
    assert_eq!(setup.api.start().await.expect("start again"), Some(port));
    // The owner is online while the server runs, and the start published the presence.
    let published = setup.presence.lock().unwrap().last().cloned().expect("a presence");
    assert_eq!(published["members"][0]["online"], json!(true));
    let answer = send(port, "GET", "/v1/compatibility", &[], None).await;
    assert_eq!(answer.status, 200);
    setup.api.stop().await.expect("stop");
    assert_eq!(setup.api.port(), None);
    let published = setup.presence.lock().unwrap().last().cloned().expect("a presence");
    assert_eq!(published["members"][0]["online"], json!(false));
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err(), "the socket is closed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answers_have_the_headers_and_body_of_json() {
    let setup = setup(None, true);
    let port = setup.api.start().await.unwrap().unwrap();
    let answer = send(port, "GET", "/v1/compatibility", &[], None).await;
    assert_eq!(answer.header("cache-control"), Some("no-store"));
    assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(answer.header("content-type"), Some("application/json; charset=utf-8"));
    let value = answer.json();
    assert_eq!(value["appVersion"], json!("0.0.0"));
    assert_eq!(value["protocol"], json!({ "minimum": 1, "maximum": 10 }));
    // The Rust host serves no optional capability yet.
    assert_eq!(value["capabilities"], json!([]));
    setup.api.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_without_protocol_headers_must_update() {
    let setup = setup(Some("1.2.3"), true);
    let port = setup.api.start().await.unwrap().unwrap();
    let answer = send(port, "GET", "/v1/identity", &[], None).await;
    assert_eq!(answer.status, 426);
    let value = answer.json();
    assert_eq!(value["code"], json!("client_update_required"));
    assert_eq!(value["host"]["appVersion"], json!("1.2.3"));
    let answer = send(
        port,
        "GET",
        "/v1/identity",
        &[("CodeBot-Protocol-Version", "abc"), ("CodeBot-App-Version", "1.2.3")],
        None,
    )
    .await;
    assert_eq!(answer.status, 400);
    assert_eq!(answer.json()["code"], json!("protocol_error"));
    // The compatibility route is public and comes before the check.
    assert_eq!(send(port, "GET", "/v1/compatibility", &[], None).await.status, 200);
    setup.api.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sign_in_then_the_member_routes() {
    let setup = setup(None, true);
    let port = setup.api.start().await.unwrap().unwrap();
    let identity = send(port, "GET", "/v1/identity", &[], None).await.json();
    let stored = setup.store.lock().identity().expect("an identity");
    assert_eq!(identity["serverId"], json!(stored.server_id));
    assert_eq!(identity["serverName"], json!("Test Server"));

    let token = login(port).await;
    let bearer = format!("Bearer {token}");
    let me = send(port, "GET", "/v1/me", &[("Authorization", &bearer)], None).await;
    assert_eq!(me.status, 200);
    assert_eq!(me.json()["username"], json!(OWNER));
    assert_eq!(me.json()["role"], json!("owner"));

    let members = send(port, "GET", "/v1/team/members", &[("Authorization", &bearer)], None).await;
    assert_eq!(members.status, 200);
    assert_eq!(members.json().as_array().map(Vec::len), Some(1));

    let presence = send(port, "GET", "/v1/team/presence", &[("Authorization", &bearer)], None).await.json();
    assert_eq!(presence["serverId"], json!(stored.server_id));
    assert_eq!(presence["members"][0]["online"], json!(true));
    assert_eq!(presence["members"][0]["typingAgentId"], Value::Null);

    let sessions = send(port, "GET", "/v1/team/sessions", &[("Authorization", &bearer)], None).await.json();
    assert_eq!(sessions.as_array().map(Vec::len), Some(1));

    // A route of a group the Rust host does not serve yet.
    let unknown = send(port, "GET", "/v1/agents", &[("Authorization", &bearer)], None).await;
    assert_eq!(unknown.status, 404);
    assert_eq!(unknown.json(), json!({ "error": "Route not found." }));

    // The logo: none configured.
    let logo = send(port, "GET", "/v1/team/logo", &[("Authorization", &bearer)], None).await;
    assert_eq!(logo.status, 404);
    assert_eq!(logo.json(), json!({ "error": "Server logo not found." }));

    let logout = send(port, "POST", "/v1/auth/logout", &[("Authorization", &bearer)], None).await;
    assert_eq!(logout.status, 204);
    assert_eq!(logout.body, "");
    assert_eq!(logout.header("cache-control"), Some("no-store"));
    let after = send(port, "GET", "/v1/me", &[("Authorization", &bearer)], None).await;
    assert_eq!(after.status, 401);
    setup.api.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_with_silent_agents_refuses_at_once_and_still_takes_a_restart() {
    let setup = setup(None, true);
    let port = setup.api.start().await.unwrap().unwrap();
    let bearer = format!("Bearer {}", login(port).await);
    let ask = |method: &'static str, target: &'static str| {
        let bearer = bearer.clone();
        async move { send(port, method, target, &[("Authorization", &bearer)], None).await }
    };
    setup.api.set_agents_silent(true);
    let chats = ask("GET", "/v1/agents").await;
    let words = "The agents on that computer do not answer now. Restart CodeBot on that computer.";
    assert_eq!((chats.status, chats.json()), (503, json!({ "error": words })));
    assert_eq!(ask("GET", "/v1/me").await.status, 200);
    assert_eq!(ask("GET", "/v1/team/members").await.status, 200);
    assert_ne!(ask("POST", "/v1/admin/host/restart").await.status, 503);
    setup.api.set_agents_silent(false);
    assert_ne!(ask("GET", "/v1/agents").await.status, 503);
    setup.api.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refusals_401_400_413() {
    let setup = setup(None, true);
    let port = setup.api.start().await.unwrap().unwrap();
    let anonymous = send(port, "GET", "/v1/agents", &[], None).await;
    assert_eq!(anonymous.status, 401);
    assert_eq!(anonymous.json(), json!({ "error": "Authentication required." }));

    let wrong = json!({ "username": OWNER, "password": "nope" }).to_string();
    let refused = send(port, "POST", "/v1/auth/login", &[], Some(wrong.as_bytes())).await;
    assert_eq!(refused.status, 400);

    let broken = send(port, "POST", "/v1/auth/login", &[], Some(b"{not json")).await;
    assert_eq!(broken.status, 400);
    assert_eq!(broken.json(), json!({ "error": "A valid JSON object is required." }));

    let large = vec![b' '; 1024 * 1024 + 1];
    let too_large = send(port, "POST", "/v1/auth/login", &[], Some(&large)).await;
    assert_eq!(too_large.status, 413);
    assert_eq!(too_large.json(), json!({ "error": "Request body is too large." }));

    // The account routes answer as a host without `redeemCentralTicket`.
    let ticket = json!({ "accountTicket": "t" }).to_string();
    let account = send(port, "POST", "/v1/auth/account", &[], Some(ticket.as_bytes())).await;
    assert_eq!(account.status, 401);
    assert_eq!(account.json(), json!({ "error": "CodeBot sign-in is required." }));
    setup.api.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upgrades_are_refused_like_the_ts_upgrade_listener() {
    let setup = setup(Some("1.2.3"), true);
    let port = setup.api.start().await.unwrap().unwrap();
    let upgrade = [("Upgrade", "websocket"), ("Sec-WebSocket-Version", "13"), ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")];
    // `/v1/events` without the v1 socket protocol: 426.
    let mut headers = upgrade.to_vec();
    headers.push(("Connection", "Upgrade"));
    let answer = send(port, "GET", "/v1/events", &headers, None).await;
    assert_eq!(answer.status, 426);
    // No token: 401.
    let mut headers = upgrade.to_vec();
    headers.push(("Sec-WebSocket-Protocol", "codebot-team-v1"));
    assert_eq!(send(port, "GET", "/v1/events", &headers, None).await.status, 401);
    // A member's token on another path: 404.
    let token = login(port).await;
    let protocols = format!("codebot-team-v1, codebot-token.{token}");
    let mut headers = upgrade.to_vec();
    headers.push(("Sec-WebSocket-Protocol", &protocols));
    assert_eq!(send(port, "GET", "/v1/other", &headers, None).await.status, 404);
    assert_eq!(send(port, "GET", "/v1/remote-desktop", &headers, None).await.status, 426);
    setup.api.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unconfigured_host_has_no_identity() {
    let setup = setup(None, false);
    let port = setup.api.start().await.unwrap().unwrap();
    let identity = send(port, "GET", "/v1/identity", &[], None).await;
    assert_eq!(identity.status, 200);
    assert_eq!(identity.body, "null\n");
    let presence = setup.api.presence(None, &[], "2026-12-10T00:00:00.000Z".into());
    assert_eq!(presence, json!({ "serverId": null, "members": [], "updatedAt": "2026-12-10T00:00:00.000Z" }));
    setup.api.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typing_follows_the_running_server() {
    let setup = setup(None, true);
    assert!(!setup.api.set_local_typing(Some("agent-1".into()), true), "no typing while stopped");
    setup.api.start().await.unwrap();
    assert!(setup.api.set_local_typing(Some("agent-1".into()), true));
    assert!(!setup.api.set_local_typing(Some("agent-1".into()), true));
    setup.api.stop().await.unwrap();
    assert!(!setup.api.set_local_typing(None, false), "the stop cleared it");
}

// ------------------------------------------------------------------------------------- TypeScript recording

/// `<uuid>` for every UUID, `<time>` for every ISO time and `<thread>` for every direct thread id, as
/// `tools/record-team-api.ts` writes them.
fn placeholders(text: &str) -> String {
    let is_hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
    let fits = |bytes: &[u8], shape: &str, class: &dyn Fn(u8) -> bool| {
        bytes.len() >= shape.len()
            && shape.bytes().zip(bytes).all(|(want, got)| if want == b'x' { class(*got) } else { want == *got })
    };
    let uuid = "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx";
    let time = "xxxx-xx-xxTxx:xx:xx.xxxZ";
    let thread = "dm-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx";
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut index = 0;
    while index < bytes.len() {
        if fits(&bytes[index..], uuid, &is_hex) {
            out.push_str("<uuid>");
            index += uuid.len();
        } else if fits(&bytes[index..], time, &|byte: u8| byte.is_ascii_digit()) {
            out.push_str("<time>");
            index += time.len();
        } else if fits(&bytes[index..], thread, &is_hex) {
            out.push_str("<thread>");
            index += thread.len();
        } else {
            let character = text[index..].chars().next().expect("a character");
            out.push(character);
            index += character.len_utf8();
        }
    }
    out
}

/// Takes the capability lists out of an answer (`capabilities`, `absent`, also in `host`), to compare them apart.
fn take_capabilities(value: &mut Value, out: &mut Vec<String>) {
    if let Value::Object(map) = value {
        if let Some(Value::Array(list)) = map.remove("capabilities") {
            out.extend(list.iter().filter_map(Value::as_str).map(str::to_string));
        }
        map.remove("absent");
        if let Some(host) = map.get_mut("host") {
            take_capabilities(host, out);
        }
    }
}

/// `"sessionToken":"<session>"` for every session token that is not a named placeholder.
fn session_placeholders(text: &str) -> String {
    let key = "\"sessionToken\":\"";
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(key) {
        let (head, tail) = rest.split_at(start + key.len());
        out.push_str(head);
        let end = tail.find('"').unwrap_or(tail.len());
        let token = &tail[..end];
        let plain = !token.is_empty() && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        out.push_str(if plain { "<session>" } else { token });
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// The fake `redeemCentralTicket` of `tools/record-team-api.ts` (`ACCOUNTS`).
fn redeem(ticket: &str) -> codebot_host::ports::HostResult<Option<CentralUser>> {
    match ticket {
        "ticket-fail" => Err(HostError::plain("The account service is unreachable.")),
        "ticket-new" => Ok(Some(CentralUser {
            id: "acct-new".into(),
            email: "New.Person@Example.test".into(),
            name: Some("New Person".into()),
            avatar_url: None,
            chat_color: Some(Some("#1a2b3c".into())),
        })),
        "ticket-invited" => Ok(Some(CentralUser {
            id: "acct-invited".into(),
            email: "invited@example.test".into(),
            name: None,
            avatar_url: None,
            chat_color: None,
        })),
        _ => Ok(None),
    }
}

/// The placeholder values of the run (`<token>`, `<owner>`, `<memberToken>`, `<member>`, `<invite>`).
struct Values(Vec<(String, String)>);

impl Values {
    fn fill(&self, text: &str) -> String {
        self.0.iter().fold(text.to_string(), |out, (name, value)| out.replace(name.as_str(), value))
    }

    fn unfill(&self, text: &str) -> String {
        self.0.iter().fold(text.to_string(), |out, (name, value)| out.replace(value.as_str(), name))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_answers_match_the_typescript_recording() {
    // One change after the recording: a member gets no email address of another person, so the presence frames of
    // the member in the recording show the name. The frames of the owner are as recorded.
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/team-api.json")).expect("the recording of tools/record-team-api.ts");
    let folder = tempfile::tempdir().expect("a folder");
    let file = folder.path().join("codebot-team-server-v2.json");
    // The recorded invitations expire 24 hours after the recording; the wall clock must not decide this test, so their
    // expiry moves far ahead (an input of the run: the answers are compared as recorded).
    let team_file = fixture["teamFile"].as_str().expect("the team file").replace("\"expiresAt\":\"2026-", "\"expiresAt\":\"2099-");
    std::fs::write(&file, team_file).expect("write the team file");
    let mut store = TeamStore::open(&file);
    store.initialize().expect("the recorded team file loads");
    let api = LoopbackTeamApi::new(
        SharedTeamStore::new(store),
        Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
        Arc::new(NoBrowser),
        fixture["appVersion"].as_str().map(str::to_string),
        None,
    );
    let db = Arc::new(codebot_db::endpoints::MainDb::new(Some(folder.path().join("user-data"))));
    let chat = TeamChatStore::new(Arc::new(MainChatDb(db)));
    api.set_chat(Arc::new(chat), None);
    let port = api.start().await.expect("start").expect("a port");
    api.set_redeem_central_ticket(Arc::new(|ticket, _server_id| Box::pin(async move { redeem(&ticket) })));
    let mut values = Values(
        fixture["inviteTokens"]
            .as_object()
            .expect("the invitations")
            .iter()
            .map(|(name, token)| (name.clone(), token.as_str().unwrap_or_default().to_string()))
            .collect(),
    );
    let mut checked = 0;
    let mut differences = Vec::new();
    for entry in fixture["entries"].as_array().expect("entries") {
        let name = entry["name"].as_str().unwrap_or_default();
        let headers: Vec<(String, String)> = entry["headers"]
            .as_object()
            .expect("headers")
            .iter()
            .map(|(key, value)| (key.clone(), values.fill(value.as_str().unwrap_or_default())))
            .collect();
        let header_refs: Vec<(&str, &str)> = headers.iter().map(|(key, value)| (key.as_str(), value.as_str())).collect();
        let body = match (entry.get("body").and_then(Value::as_str), entry.get("bodySize").and_then(Value::as_u64)) {
            (Some(text), _) => Some(values.fill(text).into_bytes()),
            (None, Some(size)) => Some(vec![b' '; size as usize]),
            (None, None) => None,
        };
        let method = entry["method"].as_str().unwrap_or("GET");
        let target = values.fill(entry["target"].as_str().unwrap_or("/"));
        let answer = send(port, method, &target, &header_refs, body.as_deref()).await;
        if name == "sign in" {
            let signed_in = answer.json();
            values.0.push(("<token>".into(), signed_in["sessionToken"].as_str().expect("a token").into()));
            values.0.push(("<owner>".into(), signed_in["member"]["id"].as_str().expect("an id").into()));
        }
        if name == "join" {
            let joined = answer.json();
            values.0.push(("<memberToken>".into(), joined["sessionToken"].as_str().expect("a token").into()));
            values.0.push(("<member>".into(), joined["member"]["id"].as_str().expect("an id").into()));
        }
        checked += 1;
        let mut expected_status = entry["status"].as_i64().unwrap_or_default();
        if expected_status == -1 {
            // Node's client saw the socket reset after the TS host wrote `HTTP/1.1 426` (`socket.destroy()` races the
            // read); the TS answer is 426.
            expected_status = 426;
        }
        if i64::from(answer.status) != expected_status {
            differences.push(format!("{name}: status {} (TS {expected_status}): {}", answer.status, answer.body));
            continue;
        }
        if entry["upgrade"] == json!(true) {
            continue;
        }
        for (header, value) in entry["responseHeaders"].as_object().expect("response headers") {
            if answer.header(header) != value.as_str() {
                differences.push(format!("{name}: header {header} {:?} (TS {value})", answer.header(header)));
            }
        }
        let actual = session_placeholders(&placeholders(&values.unfill(&answer.body)));
        let expected = entry["responseBody"].as_str().unwrap_or_default();
        match (serde_json::from_str::<Value>(expected), serde_json::from_str::<Value>(&actual)) {
            (Ok(mut expected_value), Ok(mut actual_value)) => {
                if !actual.ends_with('\n') {
                    differences.push(format!("{name}: no trailing newline"));
                }
                let (mut ts_capabilities, mut rust_capabilities) = (Vec::new(), Vec::new());
                take_capabilities(&mut expected_value, &mut ts_capabilities);
                take_capabilities(&mut actual_value, &mut rust_capabilities);
                // The support window: the Rust host advertises only capabilities the TS host has, and exactly the
                // ones it serves.
                let served = api.served_capabilities();
                for capability in &rust_capabilities {
                    if !ts_capabilities.contains(capability) || !served.contains(capability) {
                        differences.push(format!("{name}: advertises {capability}"));
                    }
                }
                if !ts_capabilities.is_empty() {
                    for capability in &served {
                        if ts_capabilities.contains(capability) && !rust_capabilities.contains(capability) {
                            differences.push(format!("{name}: does not advertise {capability}"));
                        }
                    }
                }
                // The TypeScript host also hides the reason of a failure from an owner or an admin.
                if expected_value == json!({ "error": "Request failed." }) && actual_value["error"].is_string() {
                    continue;
                }
                if actual_value != expected_value {
                    differences.push(format!("{name}:\n  rust {actual_value}\n  ts   {expected_value}"));
                } else if !expected.contains("\"capabilities\"") && actual != expected {
                    // Same key order and number text as `JSON.stringify`, once the capability lists are out.
                    differences.push(format!("{name}: bytes\n  rust {actual}\n  ts   {expected}"));
                }
            }
            _ if actual != expected => differences.push(format!("{name}:\n  rust {actual:?}\n  ts   {expected:?}")),
            _ => {}
        }
    }
    let events = fixture["events"].as_array().expect("the event socket steps");
    differences.extend(replay_events(&api, port, events, &mut values).await);
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
    assert_eq!(checked, fixture["entries"].as_array().map_or(0, Vec::len));
    api.stop().await.expect("stop");
}

/// One `/v1/events` client of the replay: the text frames it got and how the server closed it.
struct Peer {
    frames: Arc<std::sync::Mutex<Vec<String>>>,
    closed: Arc<std::sync::Mutex<Option<(u16, String)>>>,
    out: tokio::sync::mpsc::UnboundedSender<Message>,
}

async fn open_peer(port: u16, token: &str) -> Peer {
    let mut request = format!("ws://127.0.0.1:{port}/v1/events").into_client_request().expect("a request");
    let protocols = format!("codebot-team-v1, codebot-token.{token}");
    request.headers_mut().insert("Sec-WebSocket-Protocol", protocols.parse().expect("a header"));
    let (socket, response) = tokio_tungstenite::connect_async(request).await.expect("the socket opens");
    assert_eq!(
        response.headers().get("sec-websocket-protocol").and_then(|value| value.to_str().ok()),
        Some("codebot-team-v1")
    );
    let frames = Arc::new(std::sync::Mutex::new(Vec::new()));
    let closed = Arc::new(std::sync::Mutex::new(None));
    let (out, mut outgoing) = tokio::sync::mpsc::unbounded_channel::<Message>();
    let (got, close) = (Arc::clone(&frames), Arc::clone(&closed));
    tokio::spawn(async move {
        let (mut sink, mut stream) = socket.split();
        loop {
            tokio::select! {
                frame = stream.next() => match frame {
                    Some(Ok(Message::Text(text))) => got.lock().unwrap().push(text.as_str().to_string()),
                    Some(Ok(Message::Close(frame))) => {
                        *close.lock().unwrap() =
                            Some(frame.map_or((1005, String::new()), |frame| (u16::from(frame.code), frame.reason.to_string())));
                        let _ = sink.close().await;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => break,
                },
                message = outgoing.recv() => match message {
                    Some(message) => {
                        let _ = sink.send(message).await;
                    }
                    None => break,
                },
            }
        }
    });
    Peer { frames, closed, out }
}

/// Replays the `events` steps of the recording: the same frames (in order, per client) and the same closes.
async fn replay_events(api: &LoopbackTeamApi, port: u16, steps: &[Value], values: &mut Values) -> Vec<String> {
    let mut differences = Vec::new();
    let mut peers: std::collections::HashMap<String, Peer> = std::collections::HashMap::new();
    for step in steps {
        let name = step["name"].as_str().unwrap_or_default();
        if let Some(entry) = step.get("http") {
            let headers: Vec<(String, String)> = entry["headers"]
                .as_object()
                .expect("headers")
                .iter()
                .map(|(key, value)| (key.clone(), values.fill(value.as_str().unwrap_or_default())))
                .collect();
            let header_refs: Vec<(&str, &str)> = headers.iter().map(|(key, value)| (key.as_str(), value.as_str())).collect();
            let body = entry["body"].as_str().map(|text| values.fill(text).into_bytes());
            let target = values.fill(entry["target"].as_str().unwrap_or("/"));
            let answer = send(port, entry["method"].as_str().unwrap_or("GET"), &target, &header_refs, body.as_deref()).await;
            if entry["name"] == json!("sign in again") {
                values.0.push(("<token2>".into(), answer.json()["sessionToken"].as_str().expect("a token").into()));
            }
            let actual = session_placeholders(&placeholders(&values.unfill(&answer.body)));
            let expected = step["responseBody"].as_str().unwrap_or_default();
            if i64::from(answer.status) != step["status"].as_i64().unwrap_or_default() || actual != expected {
                differences.push(format!("{name}: {} {actual} (TS {} {expected})", answer.status, step["status"]));
            }
        } else if step["stop"] == json!(true) {
            api.stop().await.expect("stop");
        } else if let Some(who) = step["open"].as_str() {
            let token = values.fill(step["token"].as_str().unwrap_or_default());
            peers.insert(who.to_string(), open_peer(port, &token).await);
        } else {
            let peer = peers.get(step["socket"].as_str().unwrap_or_default()).expect("an open socket");
            let message = if let Some(text) = step["text"].as_str() {
                Message::text(values.fill(text))
            } else if step["binary"] == json!(true) {
                Message::binary(vec![1u8, 2, 3])
            } else {
                Message::Close(Some(CloseFrame { code: CloseCode::Normal, reason: "".into() }))
            };
            peer.out.send(message).expect("the socket task runs");
        }
        // Wait for the recorded frames and closes, then a little longer for any extra frame.
        let expected_count = |who: &str| step["frames"][who].as_array().map_or(0, Vec::len);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let done = ["owner", "member"].iter().all(|who| {
                peers.get(*who).is_none_or(|peer| {
                    peer.frames.lock().unwrap().len() >= expected_count(who)
                        && (step["closed"].get(*who).is_none() || peer.closed.lock().unwrap().is_some())
                })
            });
            if done || tokio::time::Instant::now() > deadline {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        for who in ["owner", "member"] {
            let (frames, closed) = peers.get(who).map_or((Vec::new(), None), |peer| {
                (std::mem::take(&mut *peer.frames.lock().unwrap()), peer.closed.lock().unwrap().take())
            });
            let frames: Vec<String> = frames.iter().map(|frame| placeholders(&values.unfill(frame))).collect();
            let expected: Vec<String> = step["frames"][who]
                .as_array()
                .expect("frames")
                .iter()
                .map(|frame| frame.as_str().unwrap_or_default().to_string())
                .collect();
            if frames != expected {
                differences.push(format!("{name}: {who} frames\n  rust {frames:?}\n  ts   {expected:?}"));
            }
            let expected_close = step["closed"].get(who).map(|close| {
                (close[0].as_u64().unwrap_or_default() as u16, close[1].as_str().unwrap_or_default().to_string())
            });
            if closed != expected_close {
                differences.push(format!("{name}: {who} closed {closed:?} (TS {expected_close:?})"));
            }
        }
    }
    differences
}

/// A fake updater for the update and restart routes (`host_update`).
struct FakeUpdates {
    calls: Mutex<Vec<String>>,
    requested_by: Mutex<Option<String>>,
}

fn update_snapshot(phase: &str, restart: Value) -> Value {
    json!({
        "phase": phase,
        "currentVersion": "1.0.0",
        "availableVersion": "1.1.0",
        "progress": null,
        "errorCode": null,
        "remoteUpdates": "allowed",
        "autoDownload": true,
        "autoInstall": false,
        "restart": restart,
    })
}

impl codebot_host::api_routes::host_update::TeamHostUpdate for FakeUpdates {
    fn status(&self) -> codebot_host::ports::BoxFuture<'_, Result<Value, codebot_host::api_routes::host_update::UpdateRefusal>> {
        self.calls.lock().unwrap().push("status".into());
        let restart = match self.requested_by.lock().unwrap().as_deref() {
            Some(name) => json!({ "requestedBy": name, "mode": "now", "waitingFor": [] }),
            None => Value::Null,
        };
        Box::pin(async move { Ok(update_snapshot("ready", restart)) })
    }
    fn check(&self) -> codebot_host::ports::BoxFuture<'_, Result<Value, codebot_host::api_routes::host_update::UpdateRefusal>> {
        Box::pin(async {
            Err(codebot_host::api_routes::host_update::UpdateRefusal::new(403, "Updates from server admins are turned off on this computer."))
        })
    }
    fn start(
        &self,
        member: codebot_host::api_routes::host_update::Requester,
        mode: codebot_host::api_routes::host_update::RestartMode,
    ) -> codebot_host::ports::BoxFuture<'_, Result<Value, codebot_host::api_routes::host_update::UpdateRefusal>> {
        self.calls.lock().unwrap().push(format!("start {} {mode:?}", member.id.len()));
        Box::pin(async move {
            Ok(update_snapshot("downloading", json!({ "requestedBy": member.name, "mode": "now", "waitingFor": ["nope"] })))
        })
    }
    fn cancel(&self) -> codebot_host::ports::BoxFuture<'_, Result<Value, codebot_host::api_routes::host_update::UpdateRefusal>> {
        Box::pin(async { Ok(update_snapshot("ready", Value::Null)) })
    }
    fn settings(
        &self,
        auto_download: Option<bool>,
        auto_install: Option<bool>,
    ) -> codebot_host::ports::BoxFuture<'_, Result<Value, codebot_host::api_routes::host_update::UpdateRefusal>> {
        let _ = (auto_download, auto_install);
        Box::pin(async move { Ok(update_snapshot("ready", Value::Null)) })
    }
    fn release_status(&self) -> codebot_host::ports::BoxFuture<'_, Value> {
        Box::pin(async { json!({ "currentVersion": "1.0.0", "latestVersion": "1.1.0", "phase": "available", "method": "self-update" }) })
    }
    fn release_check(&self) -> codebot_host::ports::BoxFuture<'_, Value> {
        self.release_status()
    }
    fn can_restart(&self) -> bool {
        true
    }
    fn restart(
        &self,
        _member: codebot_host::api_routes::host_update::Requester,
    ) -> codebot_host::ports::BoxFuture<'_, Result<(), codebot_host::api_routes::host_update::UpdateRefusal>> {
        self.calls.lock().unwrap().push("restart".into());
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_updates_and_restarts_the_host() {
    let setup = setup(None, true);
    assert!(!setup.api.served_capabilities().contains("host-update-v1"));
    let fake = Arc::new(FakeUpdates { calls: Mutex::default(), requested_by: Mutex::default() });
    setup.api.install_routes(|routes| routes.set_host_update(fake.clone()));
    let served = setup.api.served_capabilities();
    for capability in ["host-update-v1", "host-member-update-v1", "host-release-v1", "host-restart-v1"] {
        assert!(served.contains(capability), "{capability} is advertised");
    }
    let port = setup.api.start().await.unwrap().unwrap();
    let token = login(port).await;
    let bearer = format!("Bearer {token}");
    let with = |capabilities: &'static str| {
        vec![
            ("Authorization", bearer.clone()),
            ("CodeBot-Protocol-Version", "9".to_string()),
            ("CodeBot-App-Version", "1.2.3".to_string()),
            ("CodeBot-Capabilities", capabilities.to_string()),
        ]
    };
    let post = |headers: Vec<(&'static str, String)>, path: &'static str, body: Value| async move {
        let headers: Vec<(&str, &str)> = headers.iter().map(|(name, value)| (*name, value.as_str())).collect();
        send(port, "POST", path, &headers, Some(body.to_string().as_bytes())).await
    };
    let all = "host-update-v1,host-release-v1,host-restart-v1";

    let status = post(with(all), "/v1/admin/host/update/status", json!({})).await;
    assert_eq!(status.status, 200, "{}", status.body);
    assert_eq!(status.json()["phase"], "ready");

    let started = post(with(all), "/v1/admin/host/update/start", json!({ "restart": "now" })).await;
    assert_eq!(started.status, 200, "{}", started.body);
    assert_eq!(started.json()["restart"]["waitingFor"], json!(["other"]));
    assert_eq!(started.json()["restart"]["requestedBy"], json!(OWNER));

    let bad = post(with(all), "/v1/admin/host/update/start", json!({ "restart": "later" })).await;
    assert_eq!(bad.status, 400);

    let refused = post(with(all), "/v1/admin/host/update/check", json!({})).await;
    assert_eq!(refused.status, 403);

    let release = post(with(all), "/v1/host/release/status", json!({})).await;
    assert_eq!(release.json()["latestVersion"], "1.1.0");

    // A client that does not declare the capability gets the unsupported answer.
    let old = post(with("host-update-v1"), "/v1/admin/host/restart", json!({})).await;
    assert_eq!(old.status, 400);

    let restart = post(with(all), "/v1/admin/host/restart", json!({})).await;
    assert_eq!(restart.status, 200, "{}", restart.body);
    assert_eq!(restart.json(), json!({}));
    assert_eq!(fake.calls.lock().unwrap().as_slice(), ["status", "start 36 Now", "restart"].map(String::from));

    // A member asks for the update when no work runs, and does not change a restart that a person asked for.
    fake.calls.lock().unwrap().clear();
    let member = "host-member-update-v1";
    let started = post(with(member), "/v1/host/update/start", json!({})).await;
    assert_eq!((started.status, started.json()["phase"].clone()), (200, json!("downloading")), "{}", started.body);
    *fake.requested_by.lock().unwrap() = Some("Kim".into());
    let kept = post(with(member), "/v1/host/update/start", json!({})).await;
    assert_eq!((kept.status, kept.json()["restart"]["requestedBy"].clone()), (200, json!("Kim")), "{}", kept.body);
    assert_eq!(fake.calls.lock().unwrap().as_slice(), ["status", "start 36 WhenIdle", "status"].map(String::from));
    let old = post(with("host-update-v1"), "/v1/host/update/start", json!({})).await;
    assert_eq!(old.status, 400);
    setup.api.stop().await.unwrap();
}
