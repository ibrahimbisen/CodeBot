use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use codebot_agent_host::channels::hooks::ChannelHooks;
use codebot_agent_host::channels::{guests, renderer};
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::{AppServices, CentralAuth, HostService, ServiceError};
use codebot_bridge::server::{EventSink, Registry};
use codebot_core::channels::host::team_api_routes::AgentRoutes;
use codebot_host::api_routes::agents::TeamAgentApi;
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::app::service_error;
use codebot_host::guest_chats::{GatewayAttach, GatewayFactory, GuestChats, GuestChatsConfig};
use codebot_host::guest_door;
use codebot_host::ports::{BoxFuture, HostResult, IdleRemoteScreen, NoBrowser, TeamApi, WebRtcGateway};
use codebot_host::service::central_user;
use codebot_team::auth::TeamRole;
use codebot_team::store::{RemoteSessionInput, SharedTeamStore, TeamStore};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const PASSWORD: &str = "correct horse battery";
const OWNER_EMAIL: &str = "ada@example.test";
const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";
const SETTLE: Duration = Duration::from_millis(500);
const SECRET: &str = "SECRET-OF-THE-OWNER";

#[derive(Default)]
struct Account {
    hosts: Mutex<HashMap<String, Value>>,
    invites: Mutex<Vec<Value>>,
    hidden: Mutex<Vec<String>>,
    removed: Mutex<Vec<String>>,
    down: AtomicBool,
    mail_down: AtomicBool,
    signed_in: AtomicBool,
}

impl Account {
    fn up(&self) -> Result<(), ServiceError> {
        if self.down.load(Ordering::SeqCst) { Err(ServiceError::new("The account service does not answer.")) } else { Ok(()) }
    }

    fn accept(&self, token: &str, email: &str, name: &str) -> Option<(String, String)> {
        let mut invites = self.invites.lock().unwrap();
        let invite = invites.iter_mut().find(|invite| invite["token"] == token && invite["email"] == email && invite["usedAt"].is_null() && invite["revokedAt"].is_null())?;
        invite["usedAt"] = json!(1_766_000_000_000_i64);
        let host_id = invite["hostId"].as_str().unwrap().to_string();
        let id = format!("guest-{}", uuid::Uuid::new_v4());
        let mut hosts = self.hosts.lock().unwrap();
        let host = hosts.get_mut(&host_id)?;
        host["members"].as_array_mut().unwrap().push(json!({ "membershipId": id, "email": email, "name": name, "avatarUrl": null, "role": invite["role"], "status": "active", "createdAt": 1_766_000_000_000_i64 }));
        Some((host_id, id))
    }

    fn active(&self, host_id: &str) -> Vec<String> {
        self.hosts.lock().unwrap().get(host_id).and_then(|host| host["members"].as_array().cloned()).unwrap_or_default().iter().filter(|member| member["status"] == "active" && member["role"] == "member").map(|member| member["email"].as_str().unwrap().to_string()).collect()
    }
}

#[async_trait]
impl CentralAuth for Account {
    async fn get_state(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "status": "signed_in", "user": { "id": "acct-1", "email": OWNER_EMAIL, "name": "Ada" } }))
    }
    async fn get_signed_in_user(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "id": "acct-1", "email": OWNER_EMAIL, "name": "Ada" }))
    }
    async fn resolve_api_url(&self, path: &str) -> Result<String, ServiceError> {
        Ok(format!("https://api.codebot.example{path}"))
    }
    async fn register_remote_host(&self, input: Value) -> Result<Value, ServiceError> {
        self.up()?;
        let id = input["hostId"].as_str().unwrap().to_string();
        let owner = json!({ "membershipId": input["ownerMembershipId"], "email": OWNER_EMAIL, "name": "Ada", "avatarUrl": null, "role": "owner", "status": "active", "createdAt": 1_766_000_000_000_i64 });
        self.hosts.lock().unwrap().entry(id).or_insert_with(|| json!({ "name": input["name"], "members": [owner] }));
        Ok(json!({}))
    }
    async fn issue_remote_host_ticket(&self, _: &str, _: Option<Value>) -> Result<Value, ServiceError> {
        self.up()?;
        Ok(json!({ "ticket": "t", "signalUrl": "wss://signal.example.test", "expiresAt": 1 }))
    }
    async fn list_remote_members(&self, host_id: &str) -> Result<Vec<Value>, ServiceError> {
        self.up()?;
        Ok(self.hosts.lock().unwrap().get(host_id).and_then(|host| host["members"].as_array().cloned()).unwrap_or_default())
    }
    async fn remove_remote_member(&self, host_id: &str, membership_id: &str) -> Result<(), ServiceError> {
        self.up()?;
        for member in self.hosts.lock().unwrap().get_mut(host_id).unwrap()["members"].as_array_mut().unwrap() {
            if member["membershipId"] == membership_id {
                member["status"] = json!("removed");
            }
        }
        Ok(())
    }
    async fn create_remote_invite(&self, host_id: &str, input: Value) -> Result<Value, ServiceError> {
        self.up()?;
        let id = format!("invite-{}", uuid::Uuid::new_v4());
        let invite = json!({ "inviteId": id, "token": format!("{}{}", uuid::Uuid::new_v4().simple(), &uuid::Uuid::new_v4().simple().to_string()[..11]), "hostId": host_id, "role": input["role"], "email": input["email"], "expiresAt": 32_472_144_000_000_i64, "usedAt": null, "revokedAt": null, "permanent": false, "useCount": 0 });
        self.invites.lock().unwrap().push(invite.clone());
        Ok(invite)
    }
    async fn list_remote_invites(&self, host_id: &str) -> Result<Vec<Value>, ServiceError> {
        self.up()?;
        Ok(self.invites.lock().unwrap().iter().filter(|invite| invite["hostId"] == host_id).cloned().collect())
    }
    async fn revoke_remote_invite(&self, invite_id: &str) -> Result<(), ServiceError> {
        self.up()?;
        for invite in self.invites.lock().unwrap().iter_mut().filter(|invite| invite["inviteId"] == invite_id) {
            invite["revokedAt"] = json!(1_766_000_000_000_i64);
        }
        Ok(())
    }
    async fn send_team_invite_email(&self, _: Value) -> Result<(), ServiceError> {
        if self.mail_down.load(Ordering::SeqCst) { Err(ServiceError::new("No mail.")) } else { Ok(()) }
    }
    async fn set_remote_host_hidden(&self, host_id: &str, hidden: bool) -> Result<(), ServiceError> {
        self.up()?;
        assert!(hidden);
        self.hidden.lock().unwrap().push(host_id.to_string());
        Ok(())
    }
    async fn remove_owned_remote_host(&self, host_id: &str) -> Result<(), ServiceError> {
        self.up()?;
        self.hosts.lock().unwrap().remove(host_id);
        self.removed.lock().unwrap().push(host_id.to_string());
        Ok(())
    }
}

struct Gateway(Arc<Mutex<Vec<String>>>);
impl WebRtcGateway for Gateway {
    fn prepare(&self) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn start(&self, _: String, _: String, _: String, _: Option<u16>) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn stop(&self) -> BoxFuture<'_, HostResult<()>> {
        Box::pin(async { Ok(()) })
    }
    fn revoke_session(&self, session_id: String) -> BoxFuture<'_, HostResult<()>> {
        self.0.lock().unwrap().push(session_id);
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct Team {
    members: Mutex<Vec<Value>>,
    invites: Mutex<Vec<Value>>,
    chats: std::sync::OnceLock<Arc<GuestChats>>,
    published: AtomicBool,
}

impl Team {
    fn chats(&self) -> &Arc<GuestChats> {
        self.chats.get().expect("the guest chats")
    }
}

#[async_trait]
impl HostService for Team {
    async fn team_members(&self) -> Vec<Value> {
        self.members.lock().unwrap().clone()
    }
    async fn team_server_id(&self) -> Option<String> {
        Some("server-1".into())
    }
    async fn team_owner_member_id(&self) -> Option<String> {
        self.members.lock().unwrap().iter().find(|member| member["username"] == "owner").and_then(|member| member["id"].as_str()).map(str::to_string)
    }
    async fn api_online(&self) -> bool {
        self.published.load(Ordering::SeqCst)
    }
    fn channel_person_is_remote(&self, person_id: &str) -> bool {
        person_id != "local" && !self.members.lock().unwrap().iter().any(|member| member["id"] == person_id && member["username"] == "owner")
    }
    fn person_can_administer(&self, person_id: &str) -> bool {
        self.members.lock().unwrap().iter().any(|member| member["id"] == person_id && matches!(member["username"].as_str(), Some("owner" | "admin")))
    }
    async fn list_invites(&self) -> Result<Value, ServiceError> {
        Ok(Value::Array(self.invites.lock().unwrap().clone()))
    }
    async fn create_invite(&self, role: &str, email: Option<&str>) -> Result<Value, ServiceError> {
        let id = format!("server-{}", uuid::Uuid::new_v4());
        let mut invite = json!({ "id": id, "role": role, "email": email, "expiresAt": "2999-01-01T00:00:00.000Z", "usedAt": null, "permanent": false, "useCount": 0 });
        self.invites.lock().unwrap().push(invite.clone());
        invite["inviteUrl"] = json!(format!("https://account.example.test/join?invite={id}"));
        Ok(invite)
    }
    async fn revoke_invite(&self, invite_id: &str) -> Result<(), ServiceError> {
        self.invites.lock().unwrap().retain(|invite| invite["id"] != invite_id);
        Ok(())
    }
    fn chat_guests_available(&self) -> bool {
        self.chats().available()
    }
    async fn chat_guest_invite(&self, channel_id: &str, chat_name: &str, email: &str) -> Result<Value, ServiceError> {
        self.chats().invite(channel_id, chat_name, email).await.map_err(service_error)
    }
    async fn chat_guest_invites(&self, channel_id: &str) -> Result<Value, ServiceError> {
        self.chats().invites(channel_id).await.map_err(service_error)
    }
    async fn chat_guest_revoke_invite(&self, channel_id: &str, invite_id: &str) -> Result<(), ServiceError> {
        self.chats().revoke_invite(channel_id, invite_id).await.map_err(service_error)
    }
    async fn chat_guests(&self, channel_id: Option<&str>, refresh: bool) -> Vec<Value> {
        self.chats().guests(channel_id, refresh).await
    }
    async fn chat_guests_end(&self, channel_id: &str, member_ids: Vec<String>) -> Result<(), ServiceError> {
        self.chats().end(channel_id, &member_ids).await.map_err(service_error)
    }
    async fn chat_guests_close(&self, channel_id: &str, only_empty: bool) -> Result<(), ServiceError> {
        if only_empty { self.chats().close_empty(channel_id).await } else { self.chats().close(channel_id).await }.map_err(service_error)
    }
    fn chat_guests_may_ask_agents(&self, channel_id: &str) -> bool {
        self.chats().may_ask_agents(channel_id)
    }
    fn set_chat_guests_may_ask_agents(&self, channel_id: &str, may_ask: bool) -> Result<(), ServiceError> {
        self.chats().set_may_ask_agents(channel_id, may_ask).map_err(service_error)
    }
}

struct Hooks(Arc<Mutex<Vec<String>>>, std::sync::Weak<AgentHost>);
impl ChannelHooks for Hooks {
    fn agents(&self) -> Vec<Value> {
        vec![json!({ "id": "max", "name": "Max", "provider": "codex" }), json!({ "id": "eve", "name": "Eve", "provider": "codex" })]
    }
    fn schedule(&self, agent_id: &str) {
        self.0.lock().unwrap().push(format!("schedule:{agent_id}"));
    }
    fn changed(&self, channel_id: &str, revision: i64, _: bool) {
        if let Some(host) = self.1.upgrade() {
            host.emit(json!({ "type": "channels-changed", "channelId": channel_id, "revision": revision }));
        }
    }
    fn queue_hold_changed(&self) {}
    fn error(&self, message: &str) {
        self.0.lock().unwrap().push(format!("error:{message}"));
    }
}

#[derive(Clone)]
struct Guest {
    id: String,
    port: u16,
    token: String,
    session: String,
}

struct Peer {
    frames: Arc<Mutex<Vec<Value>>>,
    closed: Arc<AtomicBool>,
    sink: Arc<tokio::sync::Mutex<futures_util::stream::SplitSink<tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>, Message>>>,
}

fn capability_lines(capabilities: &str) -> Vec<(String, String)> {
    let names: Vec<String> = capabilities.split(',').filter(|name| !name.is_empty()).map(str::to_string).collect();
    codebot_team::support::capability_headers(Some(10), &names)
}

fn socket_request(port: u16, path: &str, token: &str, capabilities: &str) -> tokio_tungstenite::tungstenite::handshake::client::Request {
    let mut request = format!("ws://127.0.0.1:{port}{path}").into_client_request().expect("a request");
    let headers = request.headers_mut();
    headers.insert("Sec-WebSocket-Protocol", format!("codebot-team-v1, codebot-token.{token}").parse().unwrap());
    headers.insert("CodeBot-Protocol-Version", "10".parse().unwrap());
    headers.insert("CodeBot-App-Version", "1.2.3".parse().unwrap());
    for (name, value) in capability_lines(capabilities) {
        headers.insert(tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(name.as_bytes()).unwrap(), value.parse().unwrap());
    }
    request
}

impl Peer {
    async fn open(port: u16, token: &str, capabilities: &[String]) -> Self {
        let (socket, _) = tokio_tungstenite::connect_async(socket_request(port, "/v1/events", token, &capabilities.join(","))).await.expect("the socket opens");
        let (mut sink, mut stream) = socket.split();
        let (frames, closed) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicBool::new(false)));
        sink.send(Message::text(json!({ "type": "agent-event-scope", "includeConversations": true, "capabilities": capabilities }).to_string())).await.expect("scope");
        let (got, ended) = (Arc::clone(&frames), Arc::clone(&closed));
        tokio::spawn(async move {
            while let Some(Ok(frame)) = stream.next().await {
                if let Message::Text(text) = frame {
                    got.lock().unwrap().push(serde_json::from_str(text.as_str()).expect("JSON"));
                }
            }
            ended.store(true, Ordering::SeqCst);
        });
        Self { frames, closed, sink: Arc::new(tokio::sync::Mutex::new(sink)) }
    }

    fn all(&self) -> String {
        self.frames.lock().unwrap().iter().map(Value::to_string).collect()
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        self.frames.lock().unwrap().iter().filter(|frame| frame["type"] == kind).cloned().collect()
    }

    fn kinds(&self) -> std::collections::BTreeSet<String> {
        self.frames.lock().unwrap().iter().filter_map(|frame| frame["type"].as_str().map(str::to_string)).collect()
    }
}

struct World {
    _folder: tempfile::TempDir,
    data: PathBuf,
    host: Arc<AgentHost>,
    team: Arc<Team>,
    account: Arc<Account>,
    registry: Registry,
    chats: Arc<GuestChats>,
    api: Arc<LoopbackTeamApi>,
    port: u16,
    tokens: HashMap<&'static str, String>,
    ids: HashMap<&'static str, String>,
    started: Arc<Mutex<Vec<String>>>,
    revoked: Arc<Mutex<Vec<String>>>,
    sessions: AtomicUsize,
}

async fn world() -> World {
    let folder = tempfile::tempdir().expect("a folder");
    let team_file = folder.path().join("codebot-team-server-v2.json");
    let (tokens, ids, members) = tokio::task::spawn_blocking({
        let team_file = team_file.clone();
        move || {
            let mut store = TeamStore::open(&team_file);
            store.initialize().unwrap();
            store.configure("Test Server", "owner", PASSWORD).unwrap();
            for (name, role) in [("brother", TeamRole::Member), ("admin", TeamRole::Admin)] {
                let invite = store.create_invite(role, None, false).unwrap();
                store.accept_invite(&invite.token, name, PASSWORD).unwrap();
            }
            let (mut tokens, mut ids) = (HashMap::new(), HashMap::new());
            for name in ["owner", "brother", "admin"] {
                let signed = store.login(name, PASSWORD).unwrap();
                tokens.insert(name, signed.session_token);
                ids.insert(name, signed.member.id);
            }
            let members: Vec<Value> = store
                .list_members()
                .unwrap()
                .iter()
                .map(|member| {
                    let email = if member.username == "owner" { OWNER_EMAIL.to_string() } else { format!("{}@example.test", member.username) };
                    json!({ "id": member.id, "username": member.username, "email": email, "disabled": member.disabled })
                })
                .collect();
            (tokens, ids, members)
        }
    })
    .await
    .expect("the team");
    let account = Arc::new(Account::default());
    let services = AppServices::not_ready();
    services.install_account(account.clone());
    let team = Arc::new(Team { members: Mutex::new(members), ..Team::default() });
    services.install_host(team.clone());
    let data = folder.path().join("user-data");
    std::fs::create_dir_all(&data).unwrap();
    let owner_id = ids["owner"].clone();
    let hooks = HostHooks { owner_member_id: Box::new(move || Some(owner_id.clone())), ..HostHooks::default() };
    let config = AgentHostConfig {
        user_data: data.clone(),
        home: folder.path().join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(codebot_db::endpoints::MainDb::new(None)),
        services: services.clone(),
    };
    let host = AgentHost::with_hooks(config, hooks);
    host.run(|host| async move { host.mailbox().initialize(codebot_agent_host::mailbox::Io::Spawn).await }).await.unwrap().unwrap();
    let started = Arc::new(Mutex::new(Vec::new()));
    codebot_agent_host::channels::set_hooks(&host, Arc::new(Hooks(Arc::clone(&started), Arc::downgrade(&host))));
    let mut registry = Registry::new();
    renderer::register(&mut registry, &host);
    let mut store = TeamStore::open(&team_file);
    store.initialize().unwrap();
    let store = SharedTeamStore::new(store);
    let api = Arc::new(LoopbackTeamApi::new(store.clone(), Arc::new(IdleRemoteScreen::new("darwin", false, false, None)), Arc::new(NoBrowser), Some("1.2.3".into()), None));
    let agents: Arc<dyn TeamAgentApi> = Arc::new(AgentRoutes::new(host.clone(), registry.clone()));
    let revoked = Arc::new(Mutex::new(Vec::new()));
    let gateway: GatewayFactory = {
        let revoked = Arc::clone(&revoked);
        Arc::new(move |_, _| Some((Arc::new(Gateway(Arc::clone(&revoked))) as Arc<dyn WebRtcGateway>, Box::new(|_: &Arc<codebot_host::service::HostService>| ()) as GatewayAttach)))
    };
    let chats = GuestChats::new(GuestChatsConfig { user_data: data.clone(), services: services.clone(), app_version: Some("1.2.3".into()), main_store: store, gateway: Some(gateway), signal_home: None });
    chats.set_chats(Arc::clone(&agents));
    let _ = team.chats.set(Arc::clone(&chats));
    chats.apply_account(central_user(&json!({ "id": "acct-1", "email": OWNER_EMAIL, "name": "Ada" }))).await;
    api.install_routes(|routes| {
        routes.set_chat_agents(agents);
        routes.set_chat_invites();
        routes.set_chat_guests();
    });
    codebot_agent_host::channels::invites::watch(&host);
    guests::watch(&host);
    let port = api.start().await.unwrap().expect("a port");
    let (main, doors) = (Arc::downgrade(&api), Arc::downgrade(&chats));
    services
        .agent_events()
        .subscribe(move |name, args| {
            if name != "event" {
                return;
            }
            if let Some(doors) = doors.upgrade() {
                doors.agent_event(&args[0]);
            }
            if let Some(main) = main.upgrade() {
                main.agent_event(&args[0], args.get(1).and_then(Value::as_str));
            }
        })
        .keep();
    World { _folder: folder, data, host, team, account, registry, chats, api, port, tokens, ids, started, revoked, sessions: AtomicUsize::new(0) }
}

async fn raw(port: u16, token: &str, capabilities: &str, method: &str, target: &str, body: &[u8], content_type: &str) -> (u16, String) {
    let lines: String = capability_lines(capabilities).into_iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
    let mut head = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nCodeBot-Protocol-Version: 10\r\nCodeBot-App-Version: 1.2.3\r\n{lines}Authorization: Bearer {token}\r\n"
    );
    if !body.is_empty() {
        head.push_str(&format!("Content-Type: {content_type}\r\nContent-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    stream.write_all(head.as_bytes()).await.expect("write");
    stream.write_all(body).await.expect("write body");
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.expect("read");
    let text = String::from_utf8_lossy(&answer).to_string();
    let (head, body) = text.split_once("\r\n\r\n").expect("a head");
    (head.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("a status"), body.to_string())
}

fn all_capabilities() -> Vec<String> {
    let mut names: Vec<String> = codebot_team::capabilities::registry().placements.iter().map(|item| item.name.clone()).collect();
    names.sort();
    names
}

impl World {
    async fn local(&self, method: &str, payload: Value) -> Result<Value, String> {
        let params = json!({ "serverId": "local", "payload": payload });
        self.registry.call_in_process(method, params, EventSink::channel(64).0).await.map_err(|error| error.message)
    }

    async fn guests(&self, payload: Value) -> Result<Value, String> {
        self.local("agent:channels:guests", payload).await
    }

    async fn chat(&self, id: &str, name: &str, members: Value, people: Value) {
        let talk = if members.as_array().unwrap().is_empty() { "people" } else { "agents" };
        let lead = members[0]["agentId"].clone();
        let mut draft = json!({ "name": name, "title": format!("{SECRET}-title"), "instructions": format!("{SECRET}-instructions"), "members": members, "leadAgentId": lead });
        if !people.is_null() {
            draft["people"] = people;
            draft["talk"] = json!(talk);
        }
        self.local("agent:channels:command", json!({ "type": "save", "operationId": format!("save-{id}"), "channelId": id, "draft": draft })).await.expect("the chat");
    }

    async fn say(&self, channel: &str, operation: &str, text: &str) {
        let command = json!({ "type": "send", "operationId": operation, "channelId": channel, "text": text, "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] });
        self.local("agent:channels:command", command).await.expect("the owner writes");
    }

    async fn invite(&self, channel: &str, email: &str, earlier: bool) -> (String, String) {
        let made = self.guests(json!({ "channelId": channel, "action": "invite", "email": email, "showEarlier": earlier })).await.expect("the invitation");
        let invite = made["invites"].as_array().unwrap().iter().find(|invite| invite["email"] == email).unwrap();
        let id = invite["inviteId"].as_str().unwrap().to_string();
        let token = self.account.invites.lock().unwrap().iter().find(|stored| stored["inviteId"] == id.as_str()).unwrap()["token"].as_str().unwrap().to_string();
        (id, token)
    }

    async fn refresh(&self, channel: &str) -> Value {
        self.guests(json!({ "channelId": channel, "action": "list" })).await.expect("the guests")
    }

    async fn join(&self, channel: &str, email: &str, name: &str, earlier: bool) -> Guest {
        let (_, token) = self.invite(channel, email, earlier).await;
        let (_, id) = self.account.accept(&token, email, name).expect("the invitation is used");
        self.refresh(channel).await;
        self.session(channel, &id)
    }

    fn session(&self, channel: &str, id: &str) -> Guest {
        let store = self.chats.door_store(channel).expect("the door");
        let session = format!("session-{}", self.sessions.fetch_add(1, Ordering::SeqCst));
        let input = RemoteSessionInput { session_id: session.clone(), membership_id: id.to_string(), user_id: format!("user-{id}"), role: TeamRole::Member, expires_at: None };
        let opened = store.lock().open_remote_session(input).unwrap();
        Guest { id: id.to_string(), port: self.chats.local_port(channel).expect("a port"), token: opened.session_token, session }
    }

    async fn call(&self, guest: &Guest, method: &str, target: &str, body: Value) -> (u16, Value) {
        let bytes = if body.is_null() { Vec::new() } else { body.to_string().into_bytes() };
        let (status, text) = raw(guest.port, &guest.token, &all_capabilities().join(","), method, target, &bytes, "application/json").await;
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn page(&self, guest: &Guest, channel: &str) -> (u16, Value) {
        self.call(guest, "POST", "/v1/channels/read", json!({ "channelId": channel })).await
    }

    async fn send(&self, guest: &Guest, channel: &str, operation: &str, text: &str, extra: Value) -> (u16, Value) {
        let mut command = json!({ "type": "send", "operationId": operation, "channelId": channel, "text": text, "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] });
        for (key, value) in extra.as_object().cloned().unwrap_or_default() {
            command[key] = value;
        }
        self.call(guest, "POST", "/v1/channels/commands", command).await
    }

    async fn upload(&self, guest: &Guest, name: &str) -> (u16, Value) {
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];
        let (status, text) = raw(guest.port, &guest.token, &all_capabilities().join(","), "POST", &format!("/v1/attachments?name={name}&mime=image%2Fpng"), &png, "application/octet-stream").await;
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn member(&self, who: &str, method: &str, target: &str, body: Value) -> (u16, Value) {
        let bytes = if body.is_null() { Vec::new() } else { body.to_string().into_bytes() };
        let capabilities = self.api.served_capabilities().into_iter().collect::<Vec<_>>().join(",");
        let (status, text) = raw(self.port, &self.tokens[who], &capabilities, method, target, &bytes, "application/json").await;
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn people_of(&self, channel: &str) -> Vec<String> {
        let id = channel.to_string();
        let channel = self.host.run(move |host| async move { codebot_agent_host::channels::store::store(&host).channel(&id).unwrap() }).await.unwrap();
        channel["people"].as_array().into_iter().flatten().map(|person| person["memberId"].as_str().unwrap().to_string()).collect()
    }

    fn door_id(&self, channel: &str) -> String {
        self.chats.door_store(channel).unwrap().lock().identity().unwrap().server_id
    }
}

fn texts(page: &Value) -> Vec<String> {
    page["messages"].as_array().into_iter().flatten().filter_map(|entry| entry["message"]["text"].as_str().map(str::to_string)).collect()
}

fn files(page: &Value) -> Vec<String> {
    page["messages"].as_array().into_iter().flatten().filter_map(|entry| entry["message"]["attachments"][0]["id"].as_str().map(str::to_string)).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guest_uses_one_chat_and_nothing_else_of_the_server_exists_for_them() {
    let w = world().await;
    w.chat("trip", "Trip", json!([]), json!([{ "memberId": w.ids["brother"] }])).await;
    w.chat("private", "Money", json!([{ "agentId": "eve" }]), Value::Null).await;
    w.say("trip", "t1", "before the guest").await;
    w.say("private", "p1", SECRET).await;

    tokio::time::sleep(SETTLE).await;
    w.started.lock().unwrap().clear();

    let ann = w.join("trip", ANN, "Ann", false).await;
    assert_eq!(w.people_of("trip").await, vec![w.ids["owner"].clone(), w.ids["brother"].clone(), ann.id.clone()]);
    assert!(!w.team.members.lock().unwrap().iter().any(|member| member["id"] == ann.id.as_str()), "the server does not know the guest");
    assert!(w.team.invites.lock().unwrap().is_empty(), "no server invitation was made");
    assert_eq!(w.account.hidden.lock().unwrap().clone(), vec![w.door_id("trip")], "the address of the chat is not in the owner's list");
    assert_eq!(w.account.hosts.lock().unwrap()[&w.door_id("trip")]["name"], "Chat: Trip");

    let (status, view) = w.call(&ann, "POST", "/v1/channels/guest-view", json!({})).await;
    assert_eq!((status, &view), (200, &json!({ "channelId": "trip", "memberId": ann.id, "chatName": "Trip", "hostName": "Ada", "mayAskAgents": false, "agents": [] })));
    let (status, list) = w.call(&ann, "GET", "/v1/channels", Value::Null).await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list.as_array().unwrap().iter().map(|channel| channel["id"].clone()).collect::<Vec<_>>(), vec![json!("trip")]);
    assert!(!list.to_string().contains(SECRET), "{list}");
    let (status, page) = w.page(&ann, "trip").await;
    assert_eq!(status, 200, "{page}");
    assert!(texts(&page).is_empty(), "nothing from before: {page}");
    assert!(!page.to_string().contains(SECRET));

    let peer = Peer::open(ann.port, &ann.token, &all_capabilities()).await;
    peer.sink.lock().await.send(Message::text(json!({ "type": "runtime-snapshot-request" }).to_string())).await.expect("the request of each app");
    tokio::time::sleep(SETTLE).await;
    assert!(!peer.closed.load(Ordering::SeqCst), "the live updates stay open");
    w.say("trip", "t2", "welcome").await;
    let (status, sent) = w.send(&ann, "trip", "g1", "hello", json!({ "mentionMemberIds": [w.ids["brother"]] })).await;
    assert_eq!(status, 200, "{sent}");
    assert_eq!(texts(&w.page(&ann, "trip").await.1), vec!["welcome", "hello"]);
    assert_eq!(w.member("brother", "POST", "/v1/channels/read", json!({ "channelId": "trip" })).await.1["messages"].as_array().unwrap().len(), 3);
    let through = w.page(&ann, "trip").await.1["throughSequence"].clone();
    assert_eq!(w.call(&ann, "POST", "/v1/channels/commands", json!({ "type": "read", "operationId": "r1", "channelId": "trip", "throughSequence": through })).await.0, 200);

    let (status, draft) = w.upload(&ann, "cat.png").await;
    assert!(matches!(status, 200 | 201), "{draft}");
    assert!(!draft.to_string().contains(&w.data.display().to_string()), "no folder of the owner: {draft}");
    assert_eq!(w.send(&ann, "trip", "g2", "a picture", json!({ "attachmentDraftIds": [draft["id"]] })).await.0, 200);
    let file = files(&w.page(&ann, "trip").await.1)[0].clone();
    assert_eq!(w.call(&ann, "GET", &format!("/v1/attachments/{file}"), Value::Null).await.0, 200);

    let (status, people) = w.call(&ann, "POST", "/v1/team/people", json!({ "channelId": "trip" })).await;
    assert_eq!(status, 200, "{people}");
    let names: Vec<_> = people["people"].as_array().unwrap().iter().map(|person| person["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, vec!["owner", "brother", "Ann"]);
    assert!(!people.to_string().contains('@'), "no address of a person: {people}");

    assert_eq!(w.member("brother", "POST", "/v1/channels/typing", json!({ "channelId": "trip", "typing": true })).await.0, 200);
    assert_eq!(w.call(&ann, "POST", "/v1/channels/typing", json!({ "channelId": "trip", "typing": true })).await.0, 200);
    let (status, levels) = w.call(&ann, "POST", "/v1/agent-notification-levels/set", json!({ "agentId": "trip", "level": "nothing" })).await;
    assert_eq!((status, levels["agents"].clone()), (200, json!([{ "agentId": "trip", "level": "nothing" }])));
    tokio::time::sleep(SETTLE).await;
    assert!(peer.events("channel-typing").iter().all(|event| event["memberId"] == w.ids["brother"].as_str()) && !peer.events("channel-typing").is_empty());
    assert!(!peer.events("channels-changed").is_empty());
    assert!(!peer.all().contains("private") && !peer.all().contains(SECRET), "{}", peer.all());
    assert_eq!(w.started.lock().unwrap().clone(), Vec::<String>::new(), "no agent started");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attacker_with_a_guest_login_reaches_nothing_outside_the_chat() {
    let w = world().await;
    w.chat("trip", "Trip", json!([{ "agentId": "max" }]), json!([])).await;
    w.chat("other", "Other", json!([]), json!([])).await;
    w.chat("private", "Money", json!([{ "agentId": "eve" }]), Value::Null).await;
    w.say("trip", "t0", "before-the-guest").await;
    w.say("private", "p1", SECRET).await;
    w.say("other", "o1", SECRET).await;
    w.started.lock().unwrap().clear();
    let bob = w.join("other", BOB, "Bob", true).await;
    let (_, draft) = w.upload(&bob, "secret.png").await;
    let draft_of_bob = w.upload(&bob, "draft.png").await.1["id"].as_str().unwrap().to_string();
    assert_eq!(w.send(&bob, "other", "o2", SECRET, json!({ "attachmentDraftIds": [draft["id"]] })).await.0, 200);
    let file_of_bob = files(&w.page(&bob, "other").await.1)[0].clone();
    let ann = w.join("trip", ANN, "Ann", false).await;
    let peer = Peer::open(ann.port, &ann.token, &all_capabilities()).await;
    tokio::time::sleep(SETTLE).await;

    let methods = ["GET", "POST", "PUT", "PATCH", "DELETE"];
    let routes: Value = serde_json::from_str(include_str!("../../host/tests/fixtures/guest-decisions.json")).unwrap();
    let mut tried = 0;
    for route in routes["routes"].as_object().unwrap().keys() {
        let target = route.replace(":p", "max");
        for method in methods {
            if guest_door::open_route(method, &target) {
                continue;
            }
            let (status, body) = w.call(&ann, method, &target, if method == "GET" { Value::Null } else { json!({ "channelId": "private", "agentId": "eve" }) }).await;
            assert!(matches!(status, 404 | 405), "{method} {target}: {status} {body}");
            assert!(!body.to_string().contains(SECRET), "{method} {target}");
            tried += 1;
        }
    }
    assert!(tried > 1_000, "{tried} closed calls");

    for target in ["/v1/channels/../agents", "/v1/channels/%2e%2e/team/members", "//v1/team/members", "/v1/team/members/", "/V1/team/members", "/v1/attachments/..%2f..%2fetc%2fpasswd", "/v1/attachments/%2e%2e", "/remote-screen", "/", "/v1/events"] {
        let (status, body) = w.call(&ann, "GET", target, Value::Null).await;
        assert!(status >= 400, "{target}: {status} {body}");
    }

    for channel in ["private", "other", "nope", "../trip", ""] {
        for (target, body) in [
            ("/v1/channels/read", json!({ "channelId": channel })),
            ("/v1/channels/typing", json!({ "channelId": channel, "typing": true })),
            ("/v1/team/people", json!({ "channelId": channel })),
            ("/v1/channels/commands", json!({ "type": "send", "operationId": "x", "channelId": channel, "text": "in", "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] })),
            ("/v1/channels/commands", json!({ "type": "read", "operationId": "x", "channelId": channel, "throughSequence": 99 })),
            ("/v1/agent-notification-levels/set", json!({ "agentId": channel, "level": "all" })),
        ] {
            let (status, answer) = w.call(&ann, "POST", target, body).await;
            assert!((400..500).contains(&status), "{target} {channel}: {status} {answer}");
            assert!(!answer.to_string().contains(SECRET));
        }
        assert!(w.call(&ann, "GET", &format!("/v1/channels/image?channelId={channel}&v=1"), Value::Null).await.0 >= 400);
    }
    let draft = json!({ "name": "Mine", "title": "", "instructions": "", "members": [{ "agentId": "eve" }], "leadAgentId": "eve" });
    for (kind, extra) in [("save", json!({ "draft": draft })), ("archive", json!({ "archived": true })), ("stop-task", json!({ "taskId": "t" })), ("retry", json!({ "messageId": "m" })), ("edit", json!({ "messageId": "m", "text": "x" })), ("anything", json!({}))] {
        let mut command = json!({ "type": kind, "operationId": format!("k-{kind}"), "channelId": "trip" });
        command.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let (status, body) = w.call(&ann, "POST", "/v1/channels/commands", command).await;
        assert!((400..500).contains(&status), "{kind}: {status} {body}");
    }

    for id in [&file_of_bob, &draft_of_bob] {
        for (method, target) in [("GET", format!("/v1/attachments/{id}")), ("GET", format!("/v1/attachments/{id}/preview")), ("DELETE", format!("/v1/attachments/{id}"))] {
            assert_eq!(w.call(&ann, method, &target, Value::Null).await.0, 404, "{method} {target}");
        }
        assert_eq!(w.send(&ann, "trip", &format!("steal-{id}"), "mine", json!({ "attachmentDraftIds": [id] })).await.0, 404, "another person's file does not enter the chat");
    }

    let before = w.local("agent:channels:read", json!({ "channelId": "trip" })).await.unwrap();
    let old_message = before["messages"][0]["id"].clone();
    let (status, body) = w.send(&ann, "trip", "quote", "about that", json!({ "replyToMessageId": old_message })).await;
    let page = w.page(&ann, "trip").await.1.to_string();
    assert!(!page.contains("before-the-guest") && !body.to_string().contains("before-the-guest"), "a reply does not show an older message: {status} {page}");
    let (_, older) = w.call(&ann, "POST", "/v1/channels/read", json!({ "channelId": "trip", "beforeSequence": 2 })).await;
    assert!(!older.to_string().contains("before-the-guest"), "{older}");

    for path in ["/v1/browser/live", "/v1/remote/webrtc", "/v1/terminal", "/remote-screen/socket", "/v1/events/"] {
        assert!(tokio_tungstenite::connect_async(socket_request(ann.port, path, &ann.token, "")).await.is_err(), "{path}");
    }
    assert!(tokio_tungstenite::connect_async(socket_request(ann.port, "/v1/events", &bob.token, "")).await.is_err(), "a login of another chat");
    assert!(tokio_tungstenite::connect_async(socket_request(w.port, "/v1/events", &ann.token, "")).await.is_err(), "the server itself refuses the login");
    for target in ["/v1/channels", "/v1/agents", "/v1/team/members", "/v1/me"] {
        assert_eq!(raw(w.port, &ann.token, "", "GET", target, &[], "").await.0, 401, "{target} of the server");
        assert_eq!(raw(ann.port, &bob.token, "", "GET", target, &[], "").await.0, 401, "{target} with the login of another chat");
        assert!(raw(ann.port, &w.tokens["admin"], "", "GET", target, &[], "").await.0 == 401, "{target}: the doors are separate");
        assert_eq!(raw(ann.port, "", "", "GET", target, &[], "").await.0, 401, "{target}: an outsider");
    }
    for frame in [
        json!({ "type": "team-typing", "target": "max", "typing": true }),
        json!({ "type": "direct-typing", "recipientMemberId": w.ids["owner"], "typing": true }),
        json!({ "type": "agent-event-scope", "includeConversations": true, "agentIds": ["eve"], "capabilities": all_capabilities() }),
    ] {
        let _ = peer.sink.lock().await.send(Message::text(frame.to_string())).await;
    }
    for event in [
        json!({ "type": "conversation", "agentId": "eve", "text": SECRET }),
        json!({ "type": "channels-changed", "channelId": "private", "revision": 7 }),
        json!({ "type": "channel-memories-changed", "channelId": "trip", "text": SECRET }),
        json!({ "type": "channels-changed", "channelId": "trip", "revision": 7, "extra": SECRET }),
        json!({ "type": "agents-changed", "agents": [SECRET] }),
        json!({ "type": "live-page", "channelId": "trip", "text": SECRET }),
    ] {
        w.host.services().agent_events().publish("event", &json!([event]));
    }
    assert!(w.started.lock().unwrap().is_empty(), "no agent started: {:?}", w.started.lock().unwrap());
    w.say("private", "p2", SECRET).await;
    tokio::time::sleep(SETTLE).await;
    assert!(!peer.all().contains(SECRET) && !peer.all().contains("private") && !peer.all().contains("eve"), "{}", peer.all());
    let allowed = ["channels-changed", "channel-people-changed", "channel-typing", "team-presence", "team-identity"];
    assert!(peer.kinds().iter().all(|kind| allowed.contains(&kind.as_str())), "{:?}", peer.kinds());
    assert!(!peer.all().contains(OWNER_EMAIL) && !peer.all().contains(BOB), "{}", peer.all());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guest_starts_an_agent_only_when_the_owner_turned_it_on() {
    let w = world().await;
    w.chat("trip", "Trip", json!([{ "agentId": "max" }]), json!([{ "memberId": w.ids["admin"] }])).await;
    let ann = w.join("trip", ANN, "Ann", true).await;
    assert_eq!(w.send(&ann, "trip", "a1", "@Max what is the plan?", json!({})).await.0, 200, "the text is a message to the people");
    assert_eq!(w.send(&ann, "trip", "a2", "go", json!({ "recipientAgentId": "max" })).await.0, 403);
    assert_eq!(w.send(&ann, "trip", "a3", "go", json!({ "askAgents": true })).await.0, 403);
    tokio::time::sleep(SETTLE).await;
    assert!(w.started.lock().unwrap().is_empty(), "{:?}", w.started.lock().unwrap());
    let local = w.local("agent:channels:read", json!({ "channelId": "trip" })).await.unwrap();
    assert!(local["tasks"].as_array().unwrap().is_empty(), "no task waits for an approval: {local}");

    let set = json!({ "channelId": "trip", "action": "set-agents", "mayAskAgents": true });
    assert_eq!(w.member("admin", "POST", "/v1/channels/guests", set.clone()).await.0, 400, "only the owner");
    assert_eq!(w.call(&ann, "POST", "/v1/channels/guests", set.clone()).await.0, 404);
    assert_eq!(w.guests(set).await.unwrap()["mayAskAgents"], true);
    assert_eq!(w.call(&ann, "POST", "/v1/channels/guest-view", json!({})).await.1["agents"], json!([]), "the agent list of this test has no agent store");
    assert_eq!(w.send(&ann, "trip", "a4", "@Eve go", json!({ "recipientAgentId": "eve" })).await.0 / 100, 4, "an agent outside the chat");
    let (status, body) = w.send(&ann, "trip", "a5", "@Max go", json!({ "recipientAgentId": "max" })).await;
    assert_eq!(status, 200, "{body}");
    tokio::time::sleep(SETTLE).await;
    assert_eq!(w.started.lock().unwrap().clone(), vec!["schedule:max".to_string()]);
    let page = w.page(&ann, "trip").await.1;
    assert_eq!(page["tasks"], json!([]), "the work of the agent is not shown to a guest");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_guest_loses_everything_at_once() {
    let w = world().await;
    w.chat("trip", "Trip", json!([]), json!([{ "memberId": w.ids["brother"] }])).await;
    let ann = w.join("trip", ANN, "Ann", true).await;
    let phone = w.session("trip", &ann.id);
    let peers = [Peer::open(ann.port, &ann.token, &all_capabilities()).await, Peer::open(phone.port, &phone.token, &all_capabilities()).await];
    let (_, open) = w.invite("trip", BOB, false).await;
    assert_eq!(w.page(&ann, "trip").await.0, 200);
    let store = w.chats.door_store("trip").unwrap();

    assert_eq!(w.member("brother", "POST", "/v1/channels/guests", json!({ "channelId": "trip", "action": "remove", "memberId": ann.id })).await.0, 403, "a member does not remove");
    w.account.down.store(true, Ordering::SeqCst);
    let left = w.guests(json!({ "channelId": "trip", "action": "remove", "memberId": ann.id })).await.expect("the access ends without the account service");
    assert_eq!(left["guests"], json!([]));
    for device in [&ann, &phone] {
        for (method, target, body) in [("GET", "/v1/channels", Value::Null), ("POST", "/v1/channels/read", json!({ "channelId": "trip" })), ("GET", "/v1/me", Value::Null), ("GET", "/v1/team/presence", Value::Null)] {
            let (status, answer) = w.call(device, method, target, body).await;
            assert!(matches!(status, 401 | 404), "{method} {target}: {status} {answer}");
        }
    }
    w.say("trip", "t9", "after the removal").await;
    tokio::time::sleep(SETTLE).await;
    for (peer, device) in peers.iter().zip([&ann, &phone]) {
        assert!(peer.closed.load(Ordering::SeqCst), "the open connection closed");
        assert!(w.revoked.lock().unwrap().contains(&device.session), "the direct connection closed");
    }
    let input = RemoteSessionInput { session_id: "again".into(), membership_id: ann.id.clone(), user_id: "u".into(), role: TeamRole::Member, expires_at: None };
    let token = store.lock().open_remote_session(input).unwrap().session_token;
    let again = Guest { token, ..ann.clone() };
    assert_eq!(w.page(&again, "trip").await.0, 404, "a ticket from before the removal opens nothing");
    assert!(w.account.active(&w.door_id("trip")).contains(&ANN.to_string()), "the account service was down");

    w.account.down.store(false, Ordering::SeqCst);
    let (_, token) = w.invite("trip", ANN, false).await;
    assert_eq!(w.account.active(&w.door_id("trip")), Vec::<String>::new(), "a new invitation ends the old access first");
    let (id, _) = { let refreshed = w.refresh("trip").await; (refreshed["invites"].as_array().unwrap().iter().find(|invite| invite["email"] == ANN).unwrap()["inviteId"].as_str().unwrap().to_string(), ()) };
    w.guests(json!({ "channelId": "trip", "action": "cancel", "inviteId": id })).await.unwrap();
    assert!(w.account.accept(&token, ANN, "Ann").is_none(), "a cancelled invitation does not work");

    let (door, bob) = w.account.accept(&open, BOB, "Bob").expect("the other invitation still works");
    w.refresh("trip").await;
    let bob = w.session("trip", &bob);
    assert_eq!(w.page(&bob, "trip").await.0, 200);
    assert_eq!(w.call(&bob, "POST", "/v1/team/leave", json!({})).await.0, 204);
    tokio::time::sleep(SETTLE * 4).await;
    assert!(!w.people_of("trip").await.contains(&bob.id), "the guest left");
    assert!(w.account.removed.lock().unwrap().contains(&door), "the address of a chat without guests is gone");
    assert!(w.chats.door_store("trip").is_none());
    assert!(TcpStream::connect(("127.0.0.1", bob.port)).await.is_err(), "nothing listens for guests any more");
    assert!(!w.data.join("guest-chats").read_dir().is_ok_and(|mut entries| entries.next().is_some()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_for_one_person_is_not_a_link_for_the_server() {
    let w = world().await;
    w.chat("trip", "Trip", json!([]), json!([{ "memberId": w.ids["admin"] }])).await;
    let (old, first) = w.invite("trip", ANN, false).await;
    let (new, second) = w.invite("trip", ANN, true).await;
    assert_ne!(old, new);
    assert!(w.account.accept(&first, ANN, "Ann").is_none(), "a new link replaces the old one");
    assert!(w.account.accept(&second, BOB, "Bob").is_none(), "another person does not use it");
    let (_, id) = w.account.accept(&second, ANN, "Ann").unwrap();
    assert!(w.account.accept(&second, ANN, "Ann").is_none(), "one time");
    w.refresh("trip").await;
    assert!(w.people_of("trip").await.contains(&id));
    let stored = std::fs::read_to_string(w.data.join("codebot-chat-guest-invites-v1.json")).unwrap();
    assert!(!stored.contains("https://") && !stored.contains(&second));

    assert!(w.guests(json!({ "channelId": "trip", "action": "invite", "email": ANN })).await.unwrap_err().contains("already"));
    assert!(w.guests(json!({ "channelId": "trip", "action": "invite", "email": OWNER_EMAIL })).await.is_err(), "not the owner");
    let brother = w.guests(json!({ "channelId": "trip", "action": "invite", "email": "brother@example.test" })).await.expect("a member joins at once");
    assert_eq!(brother["addedMemberId"], w.ids["brother"].as_str());
    assert!(brother["invites"].as_array().unwrap().is_empty());
    assert!(w.people_of("trip").await.contains(&w.ids["brother"]), "a member stays a member");
    assert_eq!(w.member("brother", "POST", "/v1/channels/guests", json!({ "channelId": "trip", "action": "invite", "email": "x@example.test" })).await.0, 403);
    let seen = w.member("brother", "POST", "/v1/channels/guests", json!({ "channelId": "trip", "action": "list" })).await.1;
    assert!(!seen.to_string().contains('@') && seen["canManage"] == false, "a member sees no address: {seen}");

    let email = json!({ "channelId": "trip", "action": "invite", "email": "old-app@example.test", "showEarlier": false });
    w.local("agent:channels:invites", email).await.expect("the request of an older app");
    assert!(w.team.invites.lock().unwrap().is_empty(), "an older app of the inviter also makes a guest, not a member");

    w.account.mail_down.store(true, Ordering::SeqCst);
    assert!(w.guests(json!({ "channelId": "trip", "action": "invite", "email": "mail@example.test" })).await.is_err());
    let left = w.account.invites.lock().unwrap().iter().any(|invite| invite["email"] == "mail@example.test" && invite["revokedAt"].is_null());
    assert!(!left, "a failed invitation is not left open");

    w.account.down.store(true, Ordering::SeqCst);
    assert!(w.guests(json!({ "channelId": "trip", "action": "invite", "email": "down@example.test" })).await.is_err());
    assert!(w.team.invites.lock().unwrap().is_empty(), "no server invitation replaces a failed one");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_without_the_guest_screen_gets_nothing() {
    let w = world().await;
    w.chat("trip", "Trip", json!([]), json!([])).await;
    let ann = w.join("trip", ANN, "Ann", true).await;
    let old = all_capabilities().into_iter().filter(|name| name != guest_door::VIEW_CAPABILITY).collect::<Vec<_>>();
    for target in ["/v1/channels", "/v1/agents", "/v1/team/presence"] {
        let (status, text) = raw(ann.port, &ann.token, &old.join(","), "GET", target, &[], "").await;
        assert_eq!(status, 426, "{target}: {text}");
        assert!(text.contains("Update CodeBot"), "{text}");
    }
    let peer = Peer::open(ann.port, &ann.token, &old).await;
    tokio::time::sleep(SETTLE).await;
    w.say("trip", "t1", "hi").await;
    tokio::time::sleep(SETTLE).await;
    assert!(peer.events("channels-changed").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owner_makes_a_guest_a_member_on_purpose() {
    let w = world().await;
    w.chat("trip", "Trip", json!([]), json!([])).await;
    let ann = w.join("trip", ANN, "Ann", false).await;
    let door = w.door_id("trip");
    let ask = json!({ "channelId": "trip", "action": "make-member", "memberId": ann.id });
    assert!(w.guests(ask.clone()).await.is_err(), "the computer is not published");
    w.team.published.store(true, Ordering::SeqCst);
    let made = w.guests(ask).await.expect("the invitation to the server");
    assert!(made["memberInviteUrl"].as_str().unwrap().contains("server-"));
    assert_eq!(w.team.invites.lock().unwrap()[0]["role"], "member");
    let listed = w.local("agent:channels:server-guests", json!({})).await.unwrap();
    assert_eq!(listed["guests"][0]["chatName"], "Trip", "{listed}");
    assert_eq!(listed["guests"][0]["memberInvited"], true);
    assert_eq!(w.member("brother", "POST", "/v1/team/guests", json!({})).await.0, 403, "a member does not read the guests of the server");
    assert_eq!(w.member("admin", "POST", "/v1/team/guests", json!({})).await.1["guests"][0]["chatName"], Value::Null, "an admin outside the chat does not read its name");
    assert_eq!(w.page(&ann, "trip").await.0, 200, "still a guest");

    w.team.members.lock().unwrap().push(json!({ "id": "ann-member", "username": ANN, "email": ANN, "disabled": false }));
    w.host.services().host_events().publish("presence", &json!([{}]));
    tokio::time::sleep(SETTLE * 4).await;
    assert_eq!(w.people_of("trip").await, vec![w.ids["owner"].clone(), "ann-member".to_string()]);
    assert!(w.account.removed.lock().unwrap().contains(&door), "the guest login ended");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deleted_chat_and_a_sign_out_close_the_door() {
    let w = world().await;
    w.chat("trip", "Trip", json!([]), json!([])).await;
    let ann = w.join("trip", ANN, "Ann", false).await;
    let door = w.door_id("trip");
    w.chats.apply_account(None).await;
    assert!(TcpStream::connect(("127.0.0.1", ann.port)).await.is_err(), "signed out: nothing listens");
    w.chats.apply_account(central_user(&json!({ "id": "acct-1", "email": OWNER_EMAIL, "name": "Ada" }))).await;
    let ann = w.session("trip", &ann.id);
    assert_eq!(w.page(&ann, "trip").await.0, 200, "the chat opens again after the sign-in");
    w.local("agent:channels:delete", json!("trip")).await.expect("the chat is deleted");
    tokio::time::sleep(SETTLE * 4).await;
    assert!(w.account.removed.lock().unwrap().contains(&door));
    assert!(TcpStream::connect(("127.0.0.1", ann.port)).await.is_err());
}
