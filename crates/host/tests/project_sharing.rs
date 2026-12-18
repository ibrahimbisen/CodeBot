//! Project sharing through the real Team API routes of a loopback socket: a member who got a share, an admin and a
//! stranger ask the same routes. An unknown project and an unshared project give the same answer to a stranger.
#![allow(clippy::result_large_err)]
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use codebot_host::api_routes::ServiceFailure;
use codebot_host::api_routes::app_calls::TeamAppCalls;
use codebot_host::api_routes::project_sharing::{ChatRef, ProjectSharing, ProjectSharingBackend, Readable};
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{BoxFuture, IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_host_admin::access::{AgentAccessStore, ServerAuditStore};
use codebot_host_admin::project_shares::ProjectShareStore;
use codebot_team::auth::TeamRole;
use codebot_team::store::{SharedTeamStore, TeamStore};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PASSWORD: &str = "correct horse battery";
type Answer<'a, T> = BoxFuture<'a, Result<T, ServiceFailure>>;

struct App {
    owner_id: String,
    calls: Mutex<Vec<String>>,
}

impl TeamAppCalls for App {
    fn call<'a>(&'a self, channel: &'a str, _: Value) -> Answer<'a, Value> {
        self.calls.lock().unwrap().push(channel.to_string());
        let answer = match channel {
            "projects:list" => json!([{
                "id": "p1", "name": "Shared", "ownerId": self.owner_id, "agentIds": ["a1"], "archivedAt": null, "folders": []
            }]),
            "projects:get" => json!({ "project": { "id": "p1", "name": "Shared" } }),
            _ => json!({}),
        };
        Box::pin(async move { Ok(answer) })
    }
    fn has(&self, _: &str) -> bool {
        true
    }
    fn member_projects_root(&self) -> BoxFuture<'_, Option<std::path::PathBuf>> {
        Box::pin(async { None })
    }
    fn project_call<'a>(&'a self, channel: &'a str, _: Value, _: Option<String>, _: Option<Value>) -> Answer<'a, Value> {
        self.calls.lock().unwrap().push(format!("project_call {channel}"));
        Box::pin(async { Ok(json!({})) })
    }
}

struct Backend;

impl ProjectSharingBackend for Backend {
    fn chat_refs<'a>(&'a self, _: &'a str) -> Answer<'a, Vec<ChatRef>> {
        let row = |task: &str| ChatRef {
            agent_id: "a1".into(),
            task_id: task.into(),
            title: task.into(),
            updated_at: "2026-11-01T10:00:00.000Z".into(),
            archived: false,
            origin: "user".into(),
        };
        Box::pin(async move { Ok(vec![row("t1"), row("t2")]) })
    }
    fn read_chats<'a>(&'a self, _: &'a str, _: Value, _: Readable) -> Answer<'a, Value> {
        Box::pin(async { Ok(json!({ "chats": [], "nextCursor": null })) })
    }
    fn lock_enforced(&self, _: &str, _: &Value) -> bool {
        false
    }
    fn auto_approves(&self, _: &str) -> bool {
        false
    }
    fn remote_screen_all_members(&self) -> bool {
        false
    }
}

/// The people of the server: the owner, an admin, and three members with `chat`, `view` and no level on [`CLOSED`].
const PEOPLE: [&str; 5] = ["owner", "admin", "chatter", "viewer", "outsider"];


/// The team file with [`PEOPLE`] signed in, with their session tokens and ids. The passwords take long to hash, so all
/// tests use one file.
fn team() -> &'static (String, HashMap<&'static str, String>, HashMap<&'static str, String>) {
    static TEAM: OnceLock<(String, HashMap<&'static str, String>, HashMap<&'static str, String>)> = OnceLock::new();
    TEAM.get_or_init(|| {
        let folder = tempfile::tempdir().expect("a folder");
        let team_file = folder.path().join("codebot-team-server-v2.json");
        let mut store = TeamStore::open(&team_file);
        store.initialize().expect("initialize");
        store.configure("Test Server", "owner", PASSWORD).expect("configure");
        // The store lets three people in at a time: each person joins and gets disabled, and the test file enables them all.
        for name in &PEOPLE[1..] {
            let role = if *name == "admin" { TeamRole::Admin } else { TeamRole::Member };
            let invite = store.create_invite(role, None, false).expect("an invitation");
            let joined = store.accept_invite(&invite.token, name, PASSWORD).expect("the person joins");
            store.update_member(&joined.member.id, None, Some(true)).expect("disable");
        }
        drop(store);
        let text = std::fs::read_to_string(&team_file).expect("the team file");
        std::fs::write(&team_file, text.replace("\"disabled\":true", "\"disabled\":false").replace("\"disabled\": true", "\"disabled\": false"))
            .expect("write the team file");
        let mut store = TeamStore::open(&team_file);
        store.initialize().expect("initialize again");
        let (mut tokens, mut ids) = (HashMap::new(), HashMap::new());
        for name in PEOPLE {
            let signed = store.login(name, PASSWORD).expect("the person signs in");
            tokens.insert(name, signed.session_token);
            ids.insert(name, signed.member.id);
        }
        drop(store);
        (std::fs::read_to_string(&team_file).expect("the team file"), tokens, ids)
    })
}


struct Setup {
    api: LoopbackTeamApi,
    port: u16,
    tokens: HashMap<&'static str, String>,
    ids: HashMap<&'static str, String>,
    app: Arc<App>,
    folder: tempfile::TempDir,
}

async fn setup(with_sharing: bool) -> Setup {
    let folder = tempfile::tempdir().expect("a folder");
    let (text, tokens, ids) = tokio::task::spawn_blocking(team).await.expect("the team").clone();
    let team_file = folder.path().join("codebot-team-server-v2.json");
    std::fs::write(&team_file, text).expect("write the team file");
    let mut store = TeamStore::open(&team_file);
    store.initialize().expect("initialize");
    let store = SharedTeamStore::new(store);
    let api = LoopbackTeamApi::new(
        store.clone(),
        Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
        Arc::new(NoBrowser),
        None,
        None,
    );
    let app = Arc::new(App { owner_id: ids["owner"].clone(), calls: Mutex::default() });
    let (set_app, data) = (Arc::clone(&app), folder.path().to_path_buf());
    api.install_routes(move |routes| {
        routes.set_app(set_app);
        if with_sharing {
            let sharing = ProjectSharing::new(
                Arc::new(ProjectShareStore::new(&data)),
                Arc::new(AgentAccessStore::new(&data)),
                Arc::new(ServerAuditStore::new(&data)),
                store.clone(),
                Arc::new(Backend),
            );
            sharing.set_projects(&[json!({ "id": "p1", "ownerId": null, "agentIds": ["a1"], "archivedAt": null })]);
            routes.set_project_sharing(sharing);
        }
    });
    let port = api.start().await.expect("start").expect("a port");
    Setup { api, port, tokens, ids, app, folder }
}

impl Setup {
    async fn send(&self, who: &str, method: &str, target: &str, body: Option<Value>) -> (u16, String) {
        let capabilities = self.api.served_capabilities().into_iter().collect::<Vec<_>>().join(",");
        self.send_with(who, method, target, body, &capabilities).await
    }

    async fn send_with(&self, who: &str, method: &str, target: &str, body: Option<Value>, capabilities: &str) -> (u16, String) {
        let mut request = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nCodeBot-Protocol-Version: 10\r\n\
             CodeBot-App-Version: 1.2.3\r\nCodeBot-Capabilities: {capabilities}\r\nAuthorization: Bearer {}\r\n",
            self.port, self.tokens[who]
        );
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        if !body.is_empty() {
            request.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
        }
        request.push_str("\r\n");
        request.push_str(&body);
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.expect("connect");
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("read");
        let text = String::from_utf8_lossy(&raw).to_string();
        let (head, body) = text.split_once("\r\n\r\n").expect("a head");
        (head.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("a status"), body.to_string())
    }

    async fn post(&self, who: &str, target: &str, input: Value) -> (u16, Value) {
        let (status, body) = self.send(who, "POST", target, Some(json!({ "input": input }))).await;
        (status, serde_json::from_str(&body).unwrap_or(Value::String(body)))
    }

    /// The admin shares `p1` at `level` with the member `who`, over the real route.
    async fn share(&self, who: &str, level: &str) {
        let (status, view) = self.post("admin", "/v1/projects/sharing/get", json!({ "projectId": "p1" })).await;
        assert_eq!(status, 200, "{view}");
        let revision = view["revision"].as_u64().unwrap_or(0);
        let input = json!({
            "projectId": "p1", "revision": revision, "everyone": null,
            "trustFullAccess": true,
            "members": [{ "memberId": self.ids[who], "level": level, "chats": { "all": true, "main": [], "tasks": [] } }]
        });
        let (status, answer) = self.post("admin", "/v1/projects/sharing/set", input).await;
        assert_eq!(status, 200, "{answer}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_capability_is_advertised_only_when_sharing_is_installed() {
    let without = setup(false).await;
    assert!(!without.api.served_capabilities().contains("project-sharing-v1"));
    let with = setup(true).await;
    assert!(with.api.served_capabilities().contains("project-sharing-v1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stranger_gets_the_same_answer_for_an_unshared_and_an_unknown_project() {
    let setup = setup(true).await;
    for who in ["chatter", "outsider"] {
        for route in ["/v1/projects/get", "/v1/projects/sharing/get", "/v1/projects/sharing/chats"] {
            let shared = setup.post(who, route, json!({ "projectId": "p1" })).await;
            let unknown = setup.post(who, route, json!({ "projectId": "p-none" })).await;
            assert_eq!(shared, unknown, "{who} {route}");
            assert!(shared.0 >= 400, "{who} {route}: {shared:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_gets_what_the_share_gives_and_a_stranger_gets_nothing() {
    let setup = setup(true).await;
    setup.share("chatter", "chat").await;
    // The sharee reads the project; another member does not.
    let (status, answer) = setup.post("chatter", "/v1/projects/get", json!({ "projectId": "p1" })).await;
    assert_eq!(status, 200, "{answer}");
    let stranger = setup.post("outsider", "/v1/projects/get", json!({ "projectId": "p1" })).await;
    let unknown = setup.post("outsider", "/v1/projects/get", json!({ "projectId": "p-none" })).await;
    assert_eq!(stranger, unknown);
    // The list holds the project for the sharee and the admin only.
    for (who, expected) in [("chatter", 1), ("admin", 1), ("outsider", 0)] {
        let (status, list) = setup.post(who, "/v1/projects/list", json!(null)).await;
        assert_eq!(status, 200, "{who}: {list}");
        assert_eq!(list.as_array().map(Vec::len), Some(expected), "{who}: {list}");
    }
    // A chat level does not change the project or its sharing.
    let (status, _) = setup.post("chatter", "/v1/projects/update", json!({ "projectId": "p1", "name": "Other" })).await;
    assert_eq!(status, 403);
    let (status, _) = setup.post("chatter", "/v1/projects/sharing/set", json!({ "projectId": "p1", "revision": 0, "everyone": null, "members": [] })).await;
    assert_eq!(status, 403);
    // The sharee starts a chat; the stranger does not.
    let start = json!({ "projectId": "p1", "agentId": "a1", "prompt": "hi" });
    let (status, answer) = setup.post("chatter", "/v1/projects/chats/start", start.clone()).await;
    assert_eq!(status, 200, "{answer}");
    let (status, _) = setup.post("outsider", "/v1/projects/chats/start", start).await;
    assert!(status >= 400);
    // The sharee leaves, and then reads nothing.
    let (status, answer) = setup.post("chatter", "/v1/projects/sharing/leave", json!({ "projectId": "p1" })).await;
    assert_eq!(status, 200, "{answer}");
    let after = setup.post("chatter", "/v1/projects/get", json!({ "projectId": "p1" })).await;
    assert_eq!(after, unknown);
    drop(setup.folder);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_client_without_the_capability_sees_no_shared_project() {
    let setup = setup(true).await;
    setup.share("chatter", "view").await;
    let (status, body) = setup
        .send_with("chatter", "POST", "/v1/projects/list", Some(json!({ "input": null })), "projects-v1")
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).ok().and_then(|list| list.as_array().map(Vec::len)), Some(0));
    let (status, _) = setup.send_with("chatter", "POST", "/v1/projects/sharing/get", Some(json!({ "input": { "projectId": "p1" } })), "projects-v1").await;
    assert_eq!(status, 400);
}

#[allow(dead_code)]
fn unused(_: OnceLock<()>, _: TeamRole) {}
