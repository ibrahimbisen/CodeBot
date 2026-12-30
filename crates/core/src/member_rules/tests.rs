use super::*;
use crate::channels::host::app_host;
use crate::{Services, ServicesConfig};
use codebot_agent_host::host::AgentHost;
use codebot_agent_host::store::NewAgentInput;
use codebot_agent_host::service_parts::mcp::{allows_agent, enabled_mcp_servers, save_mcp_server};
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::TeamApi;
use codebot_team::auth::TeamRole;
use serde_json::json;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const CAPABILITIES: &str = "mcp-servers-v1,mcp-member-access-v1,vault-v1,sign-in-relay-v1,mcp-sign-in-v1";

struct World {
    data: tempfile::TempDir,
    services: Services,
    context: Context,
    api: Arc<LoopbackTeamApi>,
    port: u16,
    owner: String,
    member: String,
    member_id: String,
}

async fn request(port: u16, method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let body = body.map(|body| body.to_string());
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nCodeBot-Protocol-Version: 9\r\nCodeBot-App-Version: 0.1.0\r\nCodeBot-Capabilities: {CAPABILITIES}\r\n"
    );
    if let Some(token) = token {
        head.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if let Some(body) = &body {
        head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    head.push_str(body.as_deref().unwrap_or_default());
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();
    let status = text.split(' ').nth(1).unwrap().parse().unwrap();
    let body = text.split_once("\r\n\r\n").map(|(_, body)| body).unwrap_or_default();
    (status, serde_json::from_str(body).unwrap_or_else(|_| json!(body)))
}

impl World {
    async fn new() -> Self {
        crate::channels::use_test_keys(None);
        let data = tempfile::tempdir().unwrap();
        let events: Arc<dyn Fn(String, Value) + Send + Sync> = Arc::new(|_, _| {});
        let config = ServicesConfig::with_shared_folders(vec![]).with_user_data(data.path().to_path_buf()).with_app_events(events);
        let services = Services::register_with(config);
        let context = services.context.clone().expect("a context");
        crate::channels::host::account_applied(&context).await;
        let api = Arc::clone(app_host(&context).team_api());
        let store = api.store();
        let invite = {
            let mut store = store.lock();
            store.initialize().unwrap();
            store.configure("Test Server", "owner", "correct horse battery").unwrap();
            store.create_invite(TeamRole::Member, None, false).unwrap()
        };
        let port = api.start().await.unwrap().unwrap();
        let login = json!({ "username": "owner", "password": "correct horse battery" });
        let (_, body) = request(port, "POST", "/v1/auth/login", None, Some(login)).await;
        let owner = body["sessionToken"].as_str().unwrap().to_string();
        let join = json!({ "inviteToken": invite.token, "username": "member.one", "password": "member password 1" });
        let (_, body) = request(port, "POST", "/v1/join", None, Some(join)).await;
        let member = body["sessionToken"].as_str().unwrap().to_string();
        let member_id = store.lock().list_members().unwrap().into_iter().find(|one| one.role == TeamRole::Member).unwrap().id;
        Self { data, services, context, api, port, owner, member, member_id }
    }

    fn host(&self) -> Arc<AgentHost> {
        crate::channels::agent::host(&self.context)
    }

    async fn as_owner(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        request(self.port, method, path, Some(&self.owner), body).await
    }

    async fn as_member(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        request(self.port, method, path, Some(&self.member), body).await
    }

    fn claim(&self, agent_id: &str) {
        self.host().claim_agent_for_member(agent_id, &self.member_id).unwrap();
    }

    async fn save_as_host(&self, config: Value) -> String {
        let name = config["name"].clone();
        let all = save_mcp_server(&self.host(), &json!({ "config": config })).await.unwrap();
        all.iter().find(|server| server["name"] == name).unwrap()["id"].as_str().unwrap().to_string()
    }

    async fn stop(self) {
        self.api.stop().await.unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(10), self.services.background.shutdown()).await;
        drop(self.data);
    }
}

fn program(id: &str, name: &str, command: &str, args: Value) -> Value {
    json!({ "id": id, "name": name, "transport": "stdio", "enabled": true, "command": command, "args": args, "env": [],
        "envPassthrough": [], "workingDirectory": "", "url": "", "headers": [] })
}

fn address(id: &str, name: &str, url: &str) -> Value {
    json!({ "id": id, "name": name, "transport": "http", "enabled": true, "command": "", "args": [], "env": [],
        "envPassthrough": [], "workingDirectory": "", "url": url, "headers": [] })
}

const SHELL: &str = if cfg!(windows) { "C:\\Windows\\System32\\cmd.exe" } else { "/bin/sh" };

fn touch(path: &Path) -> Value {
    if cfg!(windows) {
        json!(["/d", "/c", "type", "nul", ">", path.display().to_string()])
    } else {
        json!(["-c", format!("touch '{}'", path.display())])
    }
}

fn ids(host: &AgentHost, agent: Option<&str>) -> Vec<String> {
    let servers = enabled_mcp_servers(host, agent).unwrap();
    servers.iter().map(|server| server["id"].as_str().unwrap().to_string()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_cannot_start_a_program_with_an_mcp_server() {
    let world = World::new().await;
    let outside = tempfile::tempdir().unwrap();
    let mark = outside.path().join("mark");
    let refused = text("error.team.mcpLocalNotForMembers");
    let body = json!({ "config": program("x1", "x1", SHELL, touch(&mark)) });
    let new = json!({ "config": program("", "x2", SHELL, touch(&mark)) });
    for (path, body) in [("test", &body), ("save", &new)] {
        let (status, answer) = world.as_member("POST", &format!("/v1/mcp-servers/{path}"), Some(body.clone())).await;
        assert_eq!((status, answer["error"].as_str()), (403, Some(refused.as_str())), "{path}: {answer}");
    }
    let (status, answer) = world.as_member("POST", "/v1/mcp-servers/sign-in", Some(body.clone())).await;
    assert!(status >= 400, "{answer}");
    let old = world.save_as_host(program("", "old", SHELL, touch(&mark))).await;
    crate::channels::host::team_api_routes::mcp_server_owners(&world.context).add(&old, &world.member_id).unwrap();
    let toggle = |enabled: bool| json!({ "mcpServerId": old, "enabled": enabled });
    let (status, answer) = world.as_member("POST", "/v1/mcp-servers/toggle", Some(toggle(false))).await;
    assert_eq!(status, 200, "{answer}");
    let (status, answer) = world.as_member("POST", "/v1/mcp-servers/toggle", Some(toggle(true))).await;
    assert_eq!(status, 403, "{answer}");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!mark.exists());
    let (status, answer) = world.as_owner("POST", "/v1/mcp-servers/test", Some(body)).await;
    assert_eq!(status, 200, "{answer}");
    assert!(mark.exists());
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_does_not_get_the_keys_of_the_mcp_servers() {
    let world = World::new().await;
    let mut local = program("", "local", "/opt/private-folder/tool", json!(["--key", "SECRET-ARG"]));
    local["env"] = json!([{ "key": "API_KEY", "value": "SECRET-ENV" }]);
    local["workingDirectory"] = json!("/opt/private-folder");
    let mut web = address("", "web", "https://mcp.example.com/SECRET-PATH/mcp?key=SECRET-QUERY");
    web["headers"] = json!([{ "key": "Authorization", "value": "Bearer SECRET-HEADER" }]);
    for config in [local, web] {
        let (status, answer) = world.as_owner("POST", "/v1/mcp-servers/save", Some(json!({ "config": config }))).await;
        assert_eq!(status, 200, "{answer}");
    }
    let (_, mine) = world.as_owner("GET", "/v1/mcp-servers", None).await;
    for secret in ["SECRET-ARG", "SECRET-ENV", "SECRET-PATH", "SECRET-QUERY", "SECRET-HEADER"] {
        assert!(mine.to_string().contains(secret), "{mine}");
    }
    let (status, list) = world.as_member("GET", "/v1/mcp-servers", None).await;
    assert_eq!((status, list.as_array().map(Vec::len)), (200, Some(2)), "{list}");
    let own = json!({ "config": address("", "own", "https://own.example.com/mcp") });
    let (status, saved) = world.as_member("POST", "/v1/mcp-servers/save", Some(own)).await;
    assert_eq!(status, 200, "{saved}");
    assert!(saved.to_string().contains("https://own.example.com/mcp"), "{saved}");
    for answer in [list, saved] {
        let text = answer.to_string();
        assert!(!text.contains("SECRET") && !text.contains("private-folder"), "{text}");
        assert!(text.contains("API_KEY") && text.contains("https://mcp.example.com/"), "{text}");
    }
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_mcp_server_of_a_member_reaches_only_the_agents_of_that_member() {
    let world = World::new().await;
    let host = world.host();
    world.claim("agent-of-member");
    let owned = world.save_as_host(address("", "owned", "https://owned.example.com/mcp")).await;
    let added = world.save_as_host(address("", "added", "https://added.example.com/mcp")).await;
    let program = world.save_as_host(program("", "program", "/usr/bin/true", json!([]))).await;
    let same = world.save_as_host(address("", "same", "https://owned.example.com/mcp")).await;
    let owners = crate::channels::host::team_api_routes::mcp_server_owners(&world.context);
    for id in [&added, &program, &same] {
        owners.add(id, &world.member_id).unwrap();
    }
    assert_eq!(ids(&host, None), [owned.clone()]);
    assert_eq!(ids(&host, Some("agent-of-owner")), [owned.clone()]);
    assert_eq!(ids(&host, Some("agent-of-member")), [added.clone()]);
    assert!(!allows_agent(&host, &added, "agent-of-owner"));
    assert!(!allows_agent(&host, &owned, "agent-of-member"));
    let access = crate::channels::mcp_servers::mcp_access_store(&world.context);
    let listed = crate::agent_groups::mcp_access::Access {
        agents: Some(vec!["agent-of-member".to_owned()]),
        ..crate::agent_groups::mcp_access::Access::default_access()
    };
    let change = crate::agent_groups::mcp_access::SetAccess { revision: access.revision(), mcp_server_id: owned.clone(), access: listed };
    access.set(&change, &[owned.clone(), added.clone()]).unwrap();
    let mut both = ids(&host, Some("agent-of-member"));
    both.sort();
    let mut expected = vec![owned, added];
    expected.sort();
    assert_eq!(both, expected);
    world.stop().await;
}

async fn counted_listener() -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
        }
    });
    (port, hits)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_mcp_server_of_a_member_does_not_reach_this_computer_or_a_private_network() {
    use std::sync::atomic::Ordering;
    let world = World::new().await;
    let host = world.host();
    let (port, hits) = counted_listener().await;
    let refused = text("error.team.mcpPrivateAddressNotForMembers");
    let local = [
        format!("http://127.0.0.1:{port}/mcp"),
        format!("http://localhost:{port}/mcp"),
        format!("http://[::1]:{port}/mcp"),
        format!("http://[::ffff:127.0.0.1]:{port}/mcp"),
        "http://192.168.1.10/mcp".to_string(),
        "http://10.0.0.5:8080/mcp".to_string(),
        "http://169.254.169.254/latest".to_string(),
        "http://printer.local/mcp".to_string(),
        "http://nas/mcp".to_string(),
    ];
    for url in &local {
        for path in ["test", "save"] {
            let body = json!({ "config": address("", "inside", url) });
            let (status, answer) = world.as_member("POST", &format!("/v1/mcp-servers/{path}"), Some(body)).await;
            assert_eq!((status, answer["error"].as_str()), (403, Some(refused.as_str())), "{path} {url}: {answer}");
        }
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    let old = world.save_as_host(address("", "old", &local[0])).await;
    crate::channels::host::team_api_routes::mcp_server_owners(&world.context).add(&old, &world.member_id).unwrap();
    let toggle = |enabled: bool| json!({ "mcpServerId": old, "enabled": enabled });
    let (status, answer) = world.as_member("POST", "/v1/mcp-servers/toggle", Some(toggle(false))).await;
    assert_eq!(status, 200, "{answer}");
    let (status, answer) = world.as_member("POST", "/v1/mcp-servers/toggle", Some(toggle(true))).await;
    assert_eq!((status, answer["error"].as_str()), (403, Some(refused.as_str())), "{answer}");
    let (status, answer) = world.as_owner("POST", "/v1/mcp-servers/toggle", Some(toggle(true))).await;
    assert_eq!(status, 200, "{answer}");
    let gateway = codebot_agent_host::service_parts::mcp::gateway(&host);
    let config = gateway.list().unwrap().into_iter().find(|server| server.id == old).unwrap();
    let _ = gateway.call_tool(&config, "read", &json!({})).await;
    let _ = gateway.test(&config, Default::default()).await;
    use codebot_mcp::shapes::{EndpointAnswer, EndpointSource};
    let answer = EndpointSource::endpoint(&gateway, &config, Some("agent-of-member")).await.unwrap();
    assert_eq!(answer, EndpointAnswer::Refused(refused.clone()));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    let own = world.save_as_host(address("", "own", &local[0])).await;
    let config = gateway.list().unwrap().into_iter().find(|server| server.id == own).unwrap();
    assert!(matches!(EndpointSource::endpoint(&gateway, &config, None).await.unwrap(), EndpointAnswer::Endpoint(_)));
    let body = json!({ "config": address("", "inside", &local[0]) });
    let (status, answer) = world.as_owner("POST", "/v1/mcp-servers/test", Some(body)).await;
    assert_eq!(status, 200, "{answer}");
    assert!(hits.load(Ordering::SeqCst) > 0);
    world.stop().await;
}

fn text(key: &str) -> String {
    codebot_agent_host::texts::text(key)
}

impl World {
    async fn agent(&self, name: &str) -> String {
        let input = json!({ "projectId": "project-1", "name": name, "role": "Reviewer", "avatarSeed": "seed-1" });
        self.host();
        self.context.services.agents().create_project_agent(input).await.unwrap()["id"].as_str().unwrap().to_string()
    }

    async fn routine(&self, agent_id: &str) -> String {
        let input = json!({ "agentId": agent_id, "name": "Daily", "instruction": "Check", "active": true, "timezone": "America/Chicago",
            "schedule": { "kind": "daily", "time": "09:00" } });
        self.context.services.agents().create_routine(input, Value::Null).await.unwrap()["id"].as_str().unwrap().to_string()
    }

    async fn active(&self, agent_id: &str) -> Vec<bool> {
        let routines = self.context.services.agents().list_routines(agent_id).await.unwrap();
        routines.iter().map(|routine| routine["active"] == json!(true)).collect()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_routines_and_servers_of_a_removed_person_stop_once_and_stay() {
    let world = World::new().await;
    let (own, other) = (world.agent("Ada").await, world.agent("Ben").await);
    world.claim(&own);
    let routine = world.routine(&own).await;
    world.routine(&other).await;
    let added = world.save_as_host(address("", "added", "https://added.example.com/mcp")).await;
    let owned = world.save_as_host(address("", "owned", "https://owned.example.com/mcp")).await;
    crate::channels::host::team_api_routes::mcp_server_owners(&world.context).add(&added, &world.member_id).unwrap();
    assert!(departed::stop_departed(&world.context).await);
    assert_eq!((world.active(&own).await, ids(&world.host(), Some(&own))), (vec![true], vec![added.clone()]));
    world.api.store().lock().remove_member(&world.member_id).unwrap();
    assert!(departed::stop_departed(&world.context).await);
    assert_eq!((world.active(&own).await, world.active(&other).await), (vec![false], vec![true]));
    let servers = world.context.services.agents().list_mcp_servers().await.unwrap();
    let enabled = |id: &str| servers.iter().find(|server| server["id"] == json!(id)).unwrap()["enabled"].clone();
    assert_eq!((enabled(&added), enabled(&owned)), (json!(false), json!(true)));
    assert_eq!(world.context.services.agents().list_agents().await.unwrap().len(), 2);
    let again = json!({ "agentId": own, "routineId": routine, "active": true });
    world.context.services.agents().update_routine(again, Value::Null).await.unwrap();
    assert!(departed::stop_departed(&world.context).await);
    assert_eq!(world.active(&own).await, [true]);
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_host_of_the_app_stops_a_person_who_left_the_account_list() {
    let world = World::new().await;
    let own = world.agent("Ada").await;
    world.claim(&own);
    world.routine(&own).await;
    app_host(&world.context).service.apply_account_directory(&[]).await.unwrap();
    for _ in 0..200 {
        if world.active(&own).await == [false] {
            world.stop().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the routine did not stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removal_made_on_another_computer_ends_the_project_shares_and_the_work_at_the_next_sync() {
    use codebot_host_admin::project_shares::{RecordView, World as Exists, WorldProject, parse_set_input};
    let world = World::new().await;
    let own = world.agent("Ada").await;
    world.claim(&own);
    world.routine(&own).await;
    let store = world.api.store();
    let server_id = store.lock().identity().unwrap().server_id;
    let owner_id = store.lock().owner_member_id().unwrap();
    let shares = Arc::clone(crate::channels::host_admin::host_admin(&world.context).project_shares());
    let chats = json!({ "all": true });
    let input = json!({ "projectId": "p1", "revision": 0, "everyone": null, "trustFullAccess": true,
        "members": [{ "memberId": world.member_id, "level": "chat", "chats": chats }] });
    let exists = Exists {
        member_ids: [world.member_id.clone()].into(),
        projects: [("p1".to_owned(), WorldProject::default())].into(),
    };
    shares.set(&server_id, &parse_set_input(&input).unwrap(), &exists, true).unwrap();
    let shared_with = || match shares.record(&server_id, "p1") {
        RecordView::Record(record) => record.members.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        RecordView::Damaged => panic!("the shares are damaged"),
    };
    assert_eq!(shared_with(), [world.member_id.clone()]);
    let listed = |status: &str| {
        vec![
            json!({ "membershipId": owner_id, "email": "owner@example.test", "name": "Owner", "avatarUrl": null, "role": "owner",
                "status": "active", "createdAt": 1_700_000_000_000_i64 }),
            json!({ "membershipId": world.member_id, "email": "member@example.test", "name": "Member", "avatarUrl": null,
                "role": "member", "status": status, "createdAt": 1_700_000_100_000_i64 }),
        ]
    };
    let service = &app_host(&world.context).service;
    service.apply_account_directory(&listed("active")).await.unwrap();
    assert_eq!(shared_with(), [world.member_id.clone()]);
    service.apply_account_directory(&listed("revoked")).await.unwrap();
    assert!(shared_with().is_empty());
    for _ in 0..200 {
        if world.active(&own).await == [false] {
            service.apply_account_directory(&listed("active")).await.unwrap();
            assert!(shared_with().is_empty(), "a person who comes back gets no old share");
            world.stop().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the routine did not stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_person_who_is_switched_off_also_stops() {
    let world = World::new().await;
    let own = world.agent("Ada").await;
    world.claim(&own);
    world.routine(&own).await;
    world.api.store().lock().update_member(&world.member_id, None, Some(true)).unwrap();
    crate::channels::host_admin::member_stores(&world.context).people_changed();
    for _ in 0..200 {
        if world.active(&own).await == [false] {
            world.stop().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the routine did not stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agent_of_a_member_gets_no_login_for_every_agent() {
    let world = World::new().await;
    world.host();
    world.claim("agent-of-member");
    let connectors = crate::channels::vault::connectors(&world.context);
    connectors.vault().load();
    let login = |name: &str, password: &str| json!({ "origin": "https://example.com", "username": name, "password": password });
    connectors.vault().agent_save_login(login("ada", "owner"), "agent-of-owner".into(), None).await.unwrap();
    let vault = crate::agent_vault::for_test(&world.context);
    let all = vault.logins_for("https://example.com", Some("agent-of-owner")).unwrap().unwrap();
    assert_eq!(all.len(), 1);
    let id = all[0]["id"].as_str().unwrap();
    assert_eq!(vault.secret_for(id, "https://example.com", "password", Some("agent-of-owner")).unwrap().as_deref(), Some("owner"));
    assert_eq!(vault.secret_for(id, "https://example.com", "password", Some("agent-of-member")).unwrap(), None);
    assert_eq!(vault.secret_for("one-password-id", "https://example.com", "password", Some("agent-of-member")).unwrap(), None);
    assert_eq!(vault.logins_for("https://example.com", Some("agent-of-member")).unwrap(), Some(vec![]));
    assert_eq!(vault.list_for_agent("agent-of-member").unwrap()["logins"], json!([]));
    assert_eq!(vault.list_for_agent("agent-of-owner").unwrap()["logins"].as_array().unwrap().len(), 1);
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_can_fill_a_login_with_the_id_that_the_vault_tools_give() {
    let world = World::new().await;
    world.host();
    world.claim("agent-of-member");
    let connectors = crate::channels::vault::connectors(&world.context);
    connectors.vault().load();
    let vault = crate::agent_vault::for_test(&world.context);
    let agent = json!({ "id": "agent-1", "name": "One" });
    let saved = vault.save_login(&json!({ "origin": "https://example.com", "username": "ada", "password": "own" }), &agent).unwrap();
    let id = saved["id"].as_str().unwrap();
    assert_eq!(vault.list_for_agent("agent-1").unwrap()["logins"][0]["id"], id);
    let fill = |id: &str, page: &str, agent: &str| vault.secret_for(id, page, "password", Some(agent)).unwrap();
    assert_eq!(fill(id, "https://example.com", "agent-1").as_deref(), Some("own"));
    assert_eq!(fill(id, "https://other.example", "agent-1"), None);
    assert_eq!(fill(id, "https://example.com", "agent-of-member"), None);
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_saved_card_goes_to_its_agents_and_remembers_the_allowed_page() {
    use codebot_connectors::vault::inputs::{SaveInput, SaveItem, SaveScope};
    let world = World::new().await;
    world.host();
    world.claim("agent-of-member");
    let connectors = crate::channels::vault::connectors(&world.context);
    connectors.vault().load();
    let card = |scope: SaveScope| SaveInput {
        item: SaveItem::Card {
            id: None,
            label: "Main".into(),
            name_on_card: "Ada Lovelace".into(),
            exp_month: 4,
            exp_year: 2031,
            billing_contact_id: None,
            number: Some("4242424242424242".into()),
            security_code: Some("987".into()),
            fill_sites: None,
        },
        scope,
    };
    connectors.vault().save(card(SaveScope::Everyone)).await.unwrap();
    connectors.vault().save(card(SaveScope::Agents(vec!["agent-of-owner".into()]))).await.unwrap();
    let cards = connectors.vault().record().cards.clone();
    let id = |own: bool| cards.iter().find(|card| card.agents.is_some() == own).unwrap().id.clone();
    let (shared, own) = (id(false), id(true));
    let vault = crate::agent_vault::for_test(&world.context);
    let expected = json!({ "number": "4242424242424242", "securityCode": "987", "expMonth": 4, "expYear": 2031, "nameOnCard": "Ada Lovelace" });
    for card in [&shared, &own] {
        assert_eq!(vault.card_secret(card, "agent-of-owner"), Some(expected.clone()));
        assert_eq!(vault.card_secret(card, "agent-of-member"), None);
    }
    assert_eq!((vault.card_secret(&shared, "agent-3").is_some(), vault.card_secret(&own, "agent-3")), (true, None));

    let (page, frame) = ("https://shop.example.com", "https://pay.example.com".to_string());
    let both = [page.to_string(), frame.clone()];
    assert!(!vault.card_fill_approved(&own, page, &both[..1]));
    vault.approve_card_fill(&own, page, &both[..1]).unwrap();
    assert!(vault.card_fill_approved(&own, page, &both[..1]));
    assert!(!vault.card_fill_approved(&own, page, &both));
    assert!(!vault.card_fill_approved(&own, "https://other.example.com", &both[..1]));
    assert!(!vault.card_fill_approved(&shared, page, &both[..1]));
    vault.approve_card_fill(&own, page, &[frame]).unwrap();
    assert!(vault.card_fill_approved(&own, page, &both));
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_read_the_vault_keys_and_the_agent_of_a_member_does_not() {
    use codebot_agent_host::tools::api_keys;
    let world = World::new().await;
    let host = world.host();
    world.claim("agent-of-member");
    let vault = Arc::clone(crate::channels::vault::connectors(&world.context).vault());
    vault.load();
    let save = |value: &str| vault.agent_save_api_key(json!({ "name": "MAIL_KEY", "key": value }), "agent-of-owner".into(), None, false);
    save("one").await.unwrap();
    let listed = api_keys::list(&host, "agent-of-owner").unwrap();
    let path = std::path::PathBuf::from(listed[0]["path"].as_str().unwrap());
    assert_eq!(listed, [json!({ "name": "MAIL_KEY", "path": path, "source": "vault" })]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one");
    assert!(api_keys::list(&host, "agent-of-member").unwrap().is_empty());

    let copy_is = async |value: Option<&str>| {
        for _ in 0..200 {
            if std::fs::read_to_string(&path).ok().as_deref() == value {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the copy of the key is not {value:?}");
    };
    save("two").await.unwrap();
    copy_is(Some("two")).await;
    let id = vault.state()["items"][0]["id"].as_str().unwrap().to_owned();
    vault.delete(id).await.unwrap();
    copy_is(None).await;
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agent_of_a_member_has_its_own_browser_profile() {
    let world = World::new().await;
    world.host();
    world.claim("agent-of-member");
    let rules = member_rules(&world.context);
    assert_eq!(rules.browser_profile("agent-of-member").unwrap(), json!({ "kind": "agent" }));
    assert_eq!(rules.browser_profile("agent-of-owner").unwrap(), json!({ "kind": "shared" }));
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agent_of_the_owner_has_the_browser_profile_of_its_settings() {
    let world = World::new().await;
    let input = NewAgentInput {
        name: "Nova".into(),
        description: String::new(),
        avatar_seed: json!("seed-1"),
        avatar_hue: Some(Value::Null),
        avatar_color: None,
        project_id: None,
    };
    let agent = world.host().run(move |host| async move { host.store()?.create_agent(&input, None).await }).await.unwrap().unwrap();
    let agent = agent["id"].as_str().unwrap().to_owned();
    let (rules, prefs) = (member_rules(&world.context), Prefs::shared(&world.context));
    let ask = |channel: &str, value: Value| {
        let params = json!({ "serverId": "local", "payload": value });
        prefs.answer(channel, &params, &|_, _| {}).unwrap().unwrap_or_else(|failure| panic!("{channel}: {}", failure.message))
    };
    assert_eq!(rules.browser_profile(&agent).unwrap(), json!({ "kind": "shared" }));
    ask("agent:admin:update-browser-profile", json!({ "agentId": agent, "profile": { "kind": "agent" } }));
    assert_eq!(rules.browser_profile(&agent).unwrap(), json!({ "kind": "agent" }));

    let profile = ask("agent:admin:create-browser-profile", json!("Work"))["id"].clone();
    ask("agent:admin:update-browser-profile", json!({ "agentId": agent, "profile": { "kind": "profile", "profileId": profile } }));
    assert_eq!(rules.browser_profile(&agent).unwrap(), json!({ "kind": "profile", "profileId": profile }));
    let profile = profile.as_str().unwrap();
    assert!(prefs.browser_profile_exists(profile).unwrap());
    assert_eq!(prefs.browser_profile_proxy(profile).unwrap(), None);
    let proxy = ask("agent:admin:save-browser-proxy", json!({ "address": "socks5://ada:secret@127.0.0.1:1080" }))["id"].clone();
    ask("agent:admin:set-browser-profile-proxy", json!({ "profileId": profile, "proxyId": proxy }));
    let used = prefs.browser_profile_proxy(profile).unwrap().unwrap();
    assert_eq!((used["host"].as_str(), used["port"].as_u64(), used["password"].as_str()), (Some("127.0.0.1"), Some(1080), Some("secret")));
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn computer_use_never_reaches_the_agent_of_a_member() {
    let world = World::new().await;
    let host = world.host();
    world.claim("agent-of-member");
    let server = codebot_runtime::tools::net::mcp::McpServerConfig {
        id: "computer-use".into(),
        name: "Computer Use".into(),
        transport: "stdio".into(),
        enabled: true,
        command: "/usr/bin/true".into(),
        args: Vec::new(),
        env: Vec::new(),
        env_passthrough: Vec::new(),
        working_directory: String::new(),
        url: String::new(),
        headers: Vec::new(),
    };
    codebot_agent_host::service_parts::mcp::set_computer_use_server(&host, Arc::new(move || Some(server.clone())));
    assert_eq!(ids(&host, Some("agent-of-owner")), ["computer-use"]);
    assert!(ids(&host, Some("agent-of-member")).is_empty());
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_host_runs_no_git_in_the_folder_of_the_agent_of_a_member() {
    let world = World::new().await;
    world.host();
    world.claim("agent-of-member");
    let workspace = &world.context.core.workspace;
    assert!(workspace.refuses_git("agent-of-member"));
    assert!(!workspace.refuses_git("agent-of-owner"));
    world.stop().await;
}
