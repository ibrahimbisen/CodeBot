//! The audience of the agent's own tools on the Rust host: who reads which chat of an agent, from the real share store
//! and the real level rule (`ProjectSharing`), for the shares that the project owner saves through the real routes.
#![allow(clippy::result_large_err)]
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use codebot_host::api_routes::ServiceFailure;
use codebot_host::api_routes::app_calls::TeamAppCalls;
use codebot_host::api_routes::project_sharing::{ChatRef, ProjectSharing, ProjectSharingBackend, Readable};
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{BoxFuture, IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_host_admin::access::{AgentAccessStore, ServerAuditStore};
use codebot_host_admin::project_shares::{Chat, ProjectShareStore};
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

    /// The admin shares `p1` at `level` with the member `who`, with the chats picked.
    async fn share_picked(&self, who: &str, level: &str, tasks: &[&str], main: &[&str]) {
        let (status, view) = self.post("admin", "/v1/projects/sharing/get", json!({ "projectId": "p1" })).await;
        assert_eq!(status, 200, "{view}");
        let revision = view["revision"].as_u64().unwrap_or(0);
        let input = json!({
            "projectId": "p1", "revision": revision, "everyone": null,
            "trustFullAccess": true,
            "members": [{ "memberId": self.ids[who], "level": level, "chats": { "all": false, "main": main, "tasks": tasks } }]
        });
        let (status, answer) = self.post("admin", "/v1/projects/sharing/set", input).await;
        assert_eq!(status, 200, "{answer}");
    }

    fn sharing(&self) -> Arc<ProjectSharing> {
        self.api.project_sharing().expect("the share rule")
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_readers_of_a_chat_are_the_limited_members_whose_pick_holds_it() {
    let setup = setup(true).await;
    setup.share_picked("chatter", "chat", &["t1"], &[]).await;
    let sharing = setup.sharing();
    let (chatter, viewer) = (setup.ids["chatter"].clone(), setup.ids["viewer"].clone());
    assert_eq!(sharing.limited_members("a1"), vec![chatter.clone()]);
    assert_eq!(sharing.readers_of("a1", &Chat::Task("t1")), vec![chatter.clone()]);
    assert!(sharing.readers_of("a1", &Chat::Task("t2")).is_empty());
    assert!(sharing.readers_of("a1", &Chat::Main).is_empty());
    assert!(sharing.limited_members("agent-in-no-project").is_empty());
    assert!(sharing.can_read_chat(&chatter, "a1", &Chat::Task("t1")));
    assert!(!sharing.can_read_chat(&chatter, "a1", &Chat::Task("t2")));
    assert!(!sharing.can_read_chat(&chatter, "a1", &Chat::Main));
    assert!(!sharing.can_read_chat(&viewer, "a1", &Chat::Task("t2")), "a member with no access to the agent reads no chat");
    for person in ["owner", "admin"] {
        assert!(sharing.can_read_chat(&setup.ids[person], "a1", &Chat::Main), "{person}");
    }
    assert!(sharing.can_read_chat("local", "a1", &Chat::Main), "a person who is not a member is not limited by a share");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_main_chat_pick_makes_the_member_a_reader_of_the_main_chat() {
    let setup = setup(true).await;
    setup.share_picked("chatter", "chat", &[], &["a1"]).await;
    let sharing = setup.sharing();
    let chatter = setup.ids["chatter"].clone();
    assert_eq!(sharing.readers_of("a1", &Chat::Main), vec![chatter.clone()]);
    assert!(sharing.can_read_chat(&chatter, "a1", &Chat::Main));
    assert!(!sharing.can_read_chat(&chatter, "a1", &Chat::Task("t1")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thread_that_a_limited_member_started_is_recorded_for_that_member_only() {
    let setup = setup(true).await;
    setup.share_picked("chatter", "chat", &["t1"], &[]).await;
    let sharing = setup.sharing();
    let (chatter, viewer) = (setup.ids["chatter"].clone(), setup.ids["viewer"].clone());
    sharing.add_started_chat("a1", &[chatter.clone(), viewer.clone(), setup.ids["admin"].clone()], "t9");
    assert!(sharing.can_read_chat(&chatter, "a1", &Chat::Task("t9")));
    assert_eq!(sharing.readers_of("a1", &Chat::Task("t9")), vec![chatter.clone()]);
    assert!(!sharing.can_read_chat(&viewer, "a1", &Chat::Task("t9")), "the record is for the limited member only");
    assert_eq!(sharing.limited_members("a1"), vec![chatter.clone()]);
    let (status, view) = setup.post("admin", "/v1/projects/sharing/get", json!({ "projectId": "p1" })).await;
    assert_eq!(status, 200, "{view}");
    let picked = view["members"][0]["chats"]["tasks"].clone();
    assert_eq!(picked, json!(["t1"]), "no entry changed: {view}");
    sharing.add_started_chat("a1", std::slice::from_ref(&chatter), "t10");
    sharing.add_started_chat("agent-in-no-project", &[chatter], "t11");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_share_nobody_is_limited() {
    let setup = setup(true).await;
    let sharing = setup.sharing();
    assert!(sharing.limited_members("a1").is_empty());
    assert!(sharing.readers_of("a1", &Chat::Main).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_with_no_share_store_gives_no_audience() {
    let without = setup(false).await;
    assert!(without.api.project_sharing().is_none());
}
