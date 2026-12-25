//! Group chat with two computers: the owner on the host Mac (signed in, the app's own IPC), the owner's second
//! computer or phone and a brother who joined the server (the Team API of a real loopback socket), and two people
//! who are not in the chat (an admin and a member). One real agent host, one real Team API, fake accounts, no model.
//!
//! The chat is private to its people: the outsiders and the admin read nothing of it (the page, the list, the unread
//! count, the files, the typing, the events). Messages between people start no agent.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use codebot_agent_host::channels::hooks::ChannelHooks;
use codebot_agent_host::channels::renderer;
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::{AppServices, CentralAuth, HostService, ServiceError};
use codebot_bridge::server::{EventSink, Registry};
use codebot_core::channels::host::team_api_routes::AgentRoutes;
use codebot_host::api_routes::agents::{Caller, TeamAgentApi};
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_team::auth::TeamRole;
use codebot_team::store::{SharedTeamStore, TeamStore};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const PASSWORD: &str = "correct horse battery";
const OWNER_EMAIL: &str = "ada@example.test";

struct Account;
#[async_trait]
impl CentralAuth for Account {
    async fn get_state(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "status": "signed_in", "user": { "id": "acct-1", "email": OWNER_EMAIL, "name": "Ada" } }))
    }
    async fn get_signed_in_user(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "id": "acct-1", "email": OWNER_EMAIL, "name": "Ada" }))
    }
}

/// The team of the host as the app's host service gives it.
#[derive(Default)]
struct Team {
    members: Mutex<Vec<Value>>,
    invites: Mutex<Vec<Value>>,
    offline: std::sync::atomic::AtomicBool,
    demoted: Mutex<Vec<String>>,
}
#[async_trait]
impl HostService for Team {
    async fn team_members(&self) -> Vec<Value> {
        self.members.lock().unwrap().clone()
    }
    async fn team_server_id(&self) -> Option<String> {
        Some("server-1".into())
    }
    async fn api_online(&self) -> bool {
        !self.offline.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn person_can_administer(&self, person_id: &str) -> bool {
        let admin = self.members.lock().unwrap().iter().any(|member| member["id"] == person_id && matches!(member["username"].as_str(), Some("owner" | "admin")));
        admin && !self.demoted.lock().unwrap().iter().any(|id| id == person_id)
    }
    async fn list_invites(&self) -> Result<Value, ServiceError> {
        Ok(Value::Array(self.invites.lock().unwrap().clone()))
    }
    async fn create_invite(&self, role: &str, email: Option<&str>) -> Result<Value, ServiceError> {
        let mut invites = self.invites.lock().unwrap();
        let id = format!("invite-{}", uuid::Uuid::new_v4());
        let invite = json!({ "id": id, "role": role, "email": email, "expiresAt": "2999-01-01T00:00:00.000Z", "usedAt": null, "permanent": false, "useCount": 0 });
        invites.push(invite.clone());
        let mut made = invite;
        made["inviteUrl"] = json!(format!("https://account.example.test/join?invite={id}"));
        Ok(made)
    }
    async fn revoke_invite(&self, invite_id: &str) -> Result<(), ServiceError> {
        self.invites.lock().unwrap().retain(|invite| invite["id"] != invite_id);
        Ok(())
    }
}

/// The channel hooks: the agents that would start are written down. A people chat must start none.
struct Hooks(Arc<Mutex<Vec<String>>>);
impl ChannelHooks for Hooks {
    fn agents(&self) -> Vec<Value> {
        vec![json!({ "id": "max", "name": "Max", "provider": "codex" })]
    }
    fn schedule(&self, agent_id: &str) {
        self.0.lock().unwrap().push(format!("schedule:{agent_id}"));
    }
    fn changed(&self, _: &str, _: i64, _: bool) {}
    fn queue_hold_changed(&self) {}
    fn error(&self, message: &str) {
        self.0.lock().unwrap().push(format!("error:{message}"));
    }
}

struct Peer {
    frames: Arc<Mutex<Vec<Value>>>,
}

impl Peer {
    async fn open(port: u16, token: &str, capabilities: &str) -> Self {
        let mut request = format!("ws://127.0.0.1:{port}/v1/events").into_client_request().expect("a request");
        let protocols = format!("codebot-team-v1, codebot-token.{token}");
        request.headers_mut().insert("Sec-WebSocket-Protocol", protocols.parse().expect("a header"));
        request.headers_mut().insert("CodeBot-Protocol-Version", "10".parse().expect("a header"));
        request.headers_mut().insert("CodeBot-App-Version", "1.2.3".parse().expect("a header"));
        request.headers_mut().insert("CodeBot-Capabilities", capabilities.parse().expect("a header"));
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("the socket opens");
        let frames = Arc::new(Mutex::new(Vec::new()));
        let got = Arc::clone(&frames);
        let scope = json!({ "type": "agent-event-scope", "includeConversations": true, "capabilities": ["group-chat-v1", "channel-chats-v1"] });
        socket.send(Message::text(scope.to_string())).await.expect("scope");
        tokio::spawn(async move {
            while let Some(Ok(frame)) = socket.next().await {
                if let Message::Text(text) = frame {
                    got.lock().unwrap().push(serde_json::from_str(text.as_str()).expect("JSON"));
                }
            }
        });
        Self { frames }
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        self.frames.lock().unwrap().iter().filter(|frame| frame["type"] == kind).cloned().collect()
    }
}

struct World {
    _folder: tempfile::TempDir,
    host: Arc<AgentHost>,
    team: Arc<Team>,
    registry: Registry,
    api: Arc<LoopbackTeamApi>,
    port: u16,
    capabilities: String,
    tokens: std::collections::HashMap<&'static str, String>,
    ids: std::collections::HashMap<&'static str, String>,
    started: Arc<Mutex<Vec<String>>>,
}

/// One team file for all steps: a password takes long to hash.
async fn world() -> World {
    let folder = tempfile::tempdir().expect("a folder");
    let team_file = folder.path().join("codebot-team-server-v2.json");
    let (tokens, ids, members) = tokio::task::spawn_blocking({
        let team_file = team_file.clone();
        move || {
            let mut store = TeamStore::open(&team_file);
            store.initialize().expect("initialize");
            store.configure("Test Server", "owner", PASSWORD).expect("configure");
            for (name, role) in [("brother", TeamRole::Member), ("carol", TeamRole::Member), ("dave", TeamRole::Member), ("admin", TeamRole::Admin)] {
                let invite = store.create_invite(role, None, false).expect("an invitation");
                let joined = store.accept_invite(&invite.token, name, PASSWORD).expect("the person joins");
                store.update_member(&joined.member.id, None, Some(true)).expect("disable");
            }
            drop(store);
            let text = std::fs::read_to_string(&team_file).expect("the team file");
            std::fs::write(&team_file, text.replace("\"disabled\":true", "\"disabled\":false").replace("\"disabled\": true", "\"disabled\": false"))
                .expect("write");
            let mut store = TeamStore::open(&team_file);
            store.initialize().expect("initialize again");
            let (mut tokens, mut ids) = (std::collections::HashMap::new(), std::collections::HashMap::new());
            for name in ["owner", "brother", "carol", "dave", "admin"] {
                let signed = store.login(name, PASSWORD).expect("the person signs in");
                tokens.insert(name, signed.session_token);
                ids.insert(name, signed.member.id);
            }
            let members: Vec<Value> = store
                .list_members()
                .expect("the members")
                .iter()
                .map(|member| {
                    let email = if member.username == "owner" { Some(OWNER_EMAIL.to_string()) } else { member.email.clone() };
                    json!({ "id": member.id, "username": member.username, "email": email, "disabled": member.disabled })
                })
                .collect();
            (tokens, ids, members)
        }
    })
    .await
    .expect("the team");
    let owner_id = ids["owner"].clone();
    let services = AppServices::not_ready();
    services.install_account(Arc::new(Account));
    let team = Arc::new(Team { members: Mutex::new(members), ..Team::default() });
    services.install_host(team.clone());
    let hooks = HostHooks { owner_member_id: { let owner = owner_id.clone(); Box::new(move || Some(owner.clone())) }, ..HostHooks::default() };
    let host = AgentHost::with_hooks(
        AgentHostConfig {
            user_data: folder.path().join("user-data"),
            home: folder.path().join("home"),
            app_version: "0.0.0".into(),
            db: Arc::new(codebot_db::endpoints::MainDb::new(None)),
            services,
        },
        hooks,
    );
    host.run(|host| async move { host.mailbox().initialize(codebot_agent_host::mailbox::Io::Spawn).await }).await.unwrap().unwrap();
    let started = Arc::new(Mutex::new(Vec::new()));
    codebot_agent_host::channels::set_hooks(&host, Arc::new(Hooks(Arc::clone(&started))));
    let mut registry = Registry::new();
    renderer::register(&mut registry, &host);
    let store = TeamStore::open(&team_file);
    let mut store = store;
    store.initialize().expect("initialize");
    let api = Arc::new(LoopbackTeamApi::new(
        SharedTeamStore::new(store),
        Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
        Arc::new(NoBrowser),
        Some("1.2.3".into()),
        None,
    ));
    let (routes_host, routes_registry) = (host.clone(), registry.clone());
    api.install_routes(move |routes| {
        routes.set_chat_agents(Arc::new(AgentRoutes::new(routes_host, routes_registry)));
        routes.set_chat_invites();
    });
    codebot_agent_host::channels::invites::watch(&host);
    let port = api.start().await.expect("start").expect("a port");
    // The app's host (`HostApp`) sends the events of the agent service to the event sockets of the Team API.
    let listening = Arc::downgrade(&api);
    host.services()
        .agent_events()
        .subscribe(move |name, args| {
            if name == "event"
                && let Some(listening) = listening.upgrade()
            {
                listening.agent_event(&args[0], args.get(1).and_then(Value::as_str));
            }
        })
        .keep();
    let capabilities = api.served_capabilities().into_iter().collect::<Vec<_>>().join(",");
    World { _folder: folder, host, team, registry, api, port, capabilities, tokens, ids, started }
}

impl World {
    /// The owner at the host Mac: the app's own IPC (the local server, the signed-in account).
    async fn local(&self, method: &str, payload: Value) -> Result<Value, String> {
        let params = json!({ "serverId": "local", "payload": payload });
        self.registry.call_in_process(method, params, EventSink::channel(64).0).await.map_err(|error| error.message)
    }

    async fn local_command(&self, command: Value) -> Result<Value, String> {
        self.local("agent:channels:command", command).await
    }

    /// A person on the Team API (a second computer, the phone, the brother's Mac).
    async fn call(&self, who: &str, method: &str, target: &str, body: Option<Value>) -> (u16, Value) {
        let (status, text) = self.raw(who, method, target, body.map(|body| body.to_string().into_bytes()), "application/json").await;
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn raw(&self, who: &str, method: &str, target: &str, body: Option<Vec<u8>>, content_type: &str) -> (u16, String) {
        let mut head = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nCodeBot-Protocol-Version: 10\r\nCodeBot-App-Version: 1.2.3\r\nCodeBot-Capabilities: {}\r\nAuthorization: Bearer {}\r\n",
            self.port, self.capabilities, self.tokens[who]
        );
        let body = body.unwrap_or_default();
        if !body.is_empty() {
            head.push_str(&format!("Content-Type: {content_type}\r\nContent-Length: {}\r\n", body.len()));
        }
        head.push_str("\r\n");
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.expect("connect");
        stream.write_all(head.as_bytes()).await.expect("write");
        stream.write_all(&body).await.expect("write body");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("read");
        let text = String::from_utf8_lossy(&raw).to_string();
        let (head, body) = text.split_once("\r\n\r\n").expect("a head");
        (head.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("a status"), body.to_string())
    }

    async fn page(&self, who: &str, channel: &str) -> (u16, Value) {
        self.call(who, "POST", "/v1/channels/read", Some(json!({ "channelId": channel }))).await
    }

    async fn op(&self, who: &str, op: &str, payload: Value) -> Value {
        let caller = Caller { id: self.ids[who].clone(), name: None, sender: None, role: if who == "admin" { TeamRole::Admin } else { TeamRole::Member }, from_chrome: false, other_device: false };
        AgentRoutes::new(self.host.clone(), self.registry.clone()).channels(op, payload, &caller).await.ok().expect("an answer")
    }

    async fn listed(&self, who: &str) -> Vec<Value> {
        let (status, body) = self.call(who, "GET", "/v1/channels", None).await;
        assert_eq!(status, 200, "{who}: {body}");
        body.as_array().cloned().or_else(|| body["channels"].as_array().cloned()).unwrap_or_default()
    }

    async fn send(&self, who: &str, channel: &str, operation: &str, text: &str, extra: Value) -> (u16, Value) {
        let mut command = json!({ "type": "send", "operationId": operation, "channelId": channel, "text": text, "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] });
        for (key, value) in extra.as_object().cloned().unwrap_or_default() {
            command[key] = value;
        }
        self.call(who, "POST", "/v1/channels/commands", Some(command)).await
    }
}

fn texts(page: &Value) -> Vec<String> {
    page["messages"].as_array().unwrap_or(&Vec::new()).iter().filter_map(|entry| entry["message"]["text"].as_str().map(str::to_string)).collect()
}

const SETTLE: Duration = Duration::from_millis(500);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_computers_and_a_phone_share_a_private_chat() {
    let w = world().await;
    let (owner, brother, carol, dave, admin) = (w.ids["owner"].clone(), w.ids["brother"].clone(), w.ids["carol"].clone(), w.ids["dave"].clone(), w.ids["admin"].clone());
    let peers = {
        let mut peers = std::collections::HashMap::new();
        for who in ["owner", "brother", "carol", "dave", "admin"] {
            peers.insert(who, Peer::open(w.port, &w.tokens[who], &w.capabilities).await);
        }
        peers
    };
    tokio::time::sleep(SETTLE).await;

    // The owner at the host Mac makes a group chat with the brother. An old channel without people exists too.
    let draft = json!({ "name": "Family", "title": "", "instructions": "", "members": [], "leadAgentId": null, "people": [{ "memberId": brother }], "talk": "people" });
    let saved = w.local_command(json!({ "type": "save", "operationId": "s1", "channelId": "g1", "draft": draft })).await.expect("the chat is saved");
    let people: Vec<_> = saved["people"].as_array().unwrap().iter().map(|person| person["memberId"].as_str().unwrap().to_string()).collect();
    assert_eq!(people, vec![owner.clone(), brother.clone()], "the creator is the owner's member id, not `local`");
    let plain = json!({ "name": "Team", "title": "", "instructions": "", "members": [], "leadAgentId": null });
    w.local_command(json!({ "type": "save", "operationId": "s2", "channelId": "plain", "draft": plain })).await.expect("an old channel");

    // Who sees the chat in the list: its people on any computer, nobody else. The old channel stays open to all.
    for (who, sees) in [("owner", true), ("brother", true), ("carol", false), ("dave", false), ("admin", false)] {
        let list = w.listed(who).await;
        assert_eq!(list.iter().any(|channel| channel["id"] == "g1"), sees, "{who} lists the chat");
        assert!(list.iter().any(|channel| channel["id"] == "plain"), "{who} lists the old channel");
    }
    let local = w.local("agent:channels:list", Value::Null).await.unwrap();
    assert!(local.as_array().unwrap().iter().any(|channel| channel["id"] == "g1"), "the owner's Mac lists the chat");

    // Both write. The owner writes at the Mac, the brother on the other computer.
    w.local_command(json!({ "type": "send", "operationId": "m1", "channelId": "g1", "text": "hello brother", "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] }))
        .await
        .expect("the owner writes");
    let (status, _) = w.send("brother", "g1", "m2", "hello owner", json!({})).await;
    assert_eq!(status, 200);
    // A double send of the same message (same operation) stays one message.
    let (status, _) = w.send("brother", "g1", "m2", "hello owner", json!({})).await;
    assert_eq!(status, 200);
    // An agent name that is not an address, a question and a reply start nothing.
    for (index, text) in ["ask Max about it later", "Max, are you there?", "mail me @Max", "see you at 5 @everyone-agents"].iter().enumerate() {
        let (status, body) = w.send("brother", "g1", &format!("n{index}"), text, json!({})).await;
        assert_eq!(status, 200, "{body}");
    }
    let (_, owner_page) = w.page("owner", "g1").await;
    let reply_to = owner_page["messages"][0]["id"].as_str().unwrap().to_string();
    let (status, body) = w.send("brother", "g1", "r1", "a reply", json!({ "replyToMessageId": reply_to })).await;
    assert_eq!(status, 200, "{body}");
    tokio::time::sleep(SETTLE).await;
    assert!(w.started.lock().unwrap().is_empty(), "no agent was scheduled: {:?}", w.started.lock().unwrap());

    // The owner reads on a second client (a Team API session) and at the Mac: the same eight messages.
    let (status, page) = w.page("owner", "g1").await;
    assert_eq!(status, 200, "{page}");
    let all = vec!["hello brother", "hello owner", "ask Max about it later", "Max, are you there?", "mail me @Max", "see you at 5 @everyone-agents", "a reply"];
    assert_eq!(texts(&page), all);
    assert!(page["tasks"].as_array().unwrap().is_empty(), "no agent task was made");
    let local_page = w.local("agent:channels:read", json!({ "channelId": "g1" })).await.unwrap();
    assert_eq!(texts(&local_page), all, "the Mac reads the same chat");
    let (_, brother_page) = w.page("brother", "g1").await;
    assert_eq!(texts(&brother_page), all);

    // Unread: the brother has one message of the owner unread, the owner has the brother's six.
    let unread = |list: &[Value]| list.iter().find(|channel| channel["id"] == "g1").map(|channel| channel["unreadCount"].as_i64().unwrap());
    assert_eq!(unread(&w.listed("brother").await), Some(1));
    assert_eq!(unread(&w.listed("owner").await), Some(6));
    let through = brother_page["throughSequence"].as_i64().unwrap();
    let (status, _) = w.call("brother", "POST", "/v1/channels/commands", Some(json!({ "type": "read", "operationId": "rd1", "channelId": "g1", "throughSequence": through }))).await;
    assert_eq!(status, 200);
    assert_eq!(unread(&w.listed("brother").await), Some(0));

    // The outsiders and the admin read nothing: not the page, not a send, not a read mark, not typing, not a file.
    for who in ["carol", "dave", "admin"] {
        let (status, body) = w.page(who, "g1").await;
        assert_eq!(status, 404, "{who}: {body}");
        assert!(!body.to_string().contains("hello"), "{who} got text of the chat");
        let (status, _) = w.send(who, "g1", &format!("x-{who}"), "let me in", json!({})).await;
        assert_eq!(status, 404, "{who} sends");
        let (status, _) = w.call(who, "POST", "/v1/channels/typing", Some(json!({ "channelId": "g1", "typing": true }))).await;
        assert_eq!(status, 404, "{who} types");
        let (status, _) = w.call(who, "POST", "/v1/channels/people/set", Some(json!({ "channelId": "g1", "revision": 1, "people": [{ "memberId": w.ids[who] }] }))).await;
        assert_eq!(status, 404, "{who} changes the people");
    }

    // The brother sends an image.
    let png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];
    let (status, draft) = {
        let (status, text) = w.raw("brother", "POST", "/v1/attachments?name=cat.png&mime=image%2Fpng", Some(png.clone()), "application/octet-stream").await;
        (status, serde_json::from_str::<Value>(&text).unwrap_or(Value::Null))
    };
    assert!(status == 200 || status == 201, "{draft}");
    let draft_id = draft["id"].as_str().expect("a draft id").to_string();
    let (status, body) = w.send("brother", "g1", "img1", "a picture", json!({ "attachmentDraftIds": [draft_id] })).await;
    assert_eq!(status, 200, "{body}");
    let (_, page) = w.page("owner", "g1").await;
    let file = page["messages"].as_array().unwrap().iter().find_map(|entry| entry["message"]["attachments"][0]["id"].as_str().map(str::to_string)).expect("the picture is in the chat");
    for (who, status) in [("owner", 200), ("brother", 200), ("carol", 404), ("dave", 404), ("admin", 404)] {
        let (got, _) = w.raw(who, "GET", &format!("/v1/attachments/{file}"), None, "").await;
        assert_eq!(got, status, "{who} opens the picture");
    }

    // Typing: the brother types, the owner and (after joining) dave hear it; the outsiders and the typist do not.
    let (status, _) = w.call("brother", "POST", "/v1/channels/typing", Some(json!({ "channelId": "g1", "typing": true }))).await;
    assert_eq!(status, 200);
    tokio::time::sleep(SETTLE).await;
    assert!(peers["owner"].events("channel-typing").iter().any(|event| event["memberId"] == json!(brother) && event["typing"] == json!(true)), "the owner hears the typing");
    for who in ["carol", "admin", "brother"] {
        assert!(peers[who].events("channel-typing").is_empty(), "{who} does not hear the typing");
    }
    for who in ["carol", "admin"] {
        assert!(peers[who].events("channels-changed").is_empty(), "{who} hears no change of the chat");
    }

    // An agent that the people ask works in a thread of the chat: its text goes to the people, not to a member who has the agent.
    let thread = w.host.run(|host| async move { codebot_agent_host::channels::store::store(&host).context("g1", "max").unwrap().thread_id }).await.unwrap();
    w.host.emit(json!({ "type": "conversation-delta", "agentId": "max", "threadId": thread, "turnId": "t1", "messageId": "x1", "delta": "secret words", "createdAt": "2026-12-18T00:00:00.000Z", "revision": 1 }));
    w.host.emit(json!({ "type": "conversation-delta", "agentId": "max", "threadId": "plain-thread", "turnId": "t2", "messageId": "x2", "delta": "open words", "createdAt": "2026-12-18T00:00:00.000Z", "revision": 1 }));
    tokio::time::sleep(SETTLE).await;
    let heard = |who: &str, word: &str| peers[who].frames.lock().unwrap().iter().any(|frame| frame.to_string().contains(word));
    for (who, sees) in [("owner", true), ("brother", true), ("carol", false), ("admin", false), ("dave", false)] {
        assert_eq!(heard(who, "secret words"), sees, "{who} hears the thread of the chat");
    }
    w.host.emit(json!({ "type": "browser-takeover-requested", "request": { "requestId": "tk", "agentId": "max", "threadId": thread, "turnId": "t1", "tabId": "tab-secret" } }));
    tokio::time::sleep(SETTLE).await;
    for who in ["carol", "admin", "dave"] {
        assert!(!heard(who, "tab-secret"), "{who} hears no takeover of the chat");
    }
    let steps = json!({ "agentId": "max", "threadId": thread, "turnId": "t1", "bytes": 5, "detail": { "stepId": "s1", "command": "secret step" } });
    w.host.step_details().record(&steps).expect("a step of the chat");
    for (who, sees) in [("owner", true), ("brother", true), ("carol", false), ("admin", false)] {
        assert_eq!(w.op(who, "may-read-turn", json!("t1")).await, json!(sees), "{who} reads the steps of the chat");
        assert_eq!(w.op(who, "may-read-thread", json!(thread)).await, json!(sees), "{who} reads the thread of the chat");
        assert_eq!(w.op(who, "hidden-files", Value::Null).await, if sees { json!([]) } else { json!([file]) }, "{who} sees the file name");
    }
    assert!(heard("carol", "open words"), "an ordinary thread still goes to everyone who has the agent");

    // Add dave: he reads from the moment he joins, and the people list of the Team API names the members.
    let (_, listed) = w.call("brother", "POST", "/v1/team/people", Some(json!({}))).await;
    assert!(listed["people"].as_array().unwrap().iter().any(|person| person["memberId"] == json!(dave)));
    let revision = |list: Vec<Value>| list.iter().find(|channel| channel["id"] == "g1").unwrap()["revision"].as_i64().unwrap();
    let rev = revision(w.listed("owner").await);
    let added = w.local("agent:channels:set-people", json!({ "channelId": "g1", "revision": rev, "people": [{ "memberId": owner }, { "memberId": brother }, { "memberId": dave }] })).await.expect("dave is added");
    // A stale revision answers an error and changes nothing.
    let stale = w.local("agent:channels:set-people", json!({ "channelId": "g1", "revision": rev, "people": [{ "memberId": owner }] })).await;
    assert!(stale.is_err(), "a stale revision is refused: {added}");
    tokio::time::sleep(SETTLE).await;
    assert!(!peers["dave"].events("channel-people-changed").is_empty(), "dave hears that he joined");
    let (status, page) = w.page("dave", "g1").await;
    assert_eq!(status, 200);
    assert!(texts(&page).is_empty(), "dave reads nothing from before he joined: {:?}", texts(&page));
    let (got, _) = w.raw("dave", "GET", &format!("/v1/attachments/{file}"), None, "").await;
    assert_eq!(got, 404, "the picture is from before dave joined");
    assert_eq!(w.op("dave", "hidden-files", Value::Null).await, json!([file]));
    let floor = w.host.run(|host| async move { codebot_agent_host::channels::store::store(&host).context_reset_sequence("g1").unwrap() }).await.unwrap();
    let since = w.listed("owner").await.iter().find(|channel| channel["id"] == "g1").unwrap()["people"][2]["since"].as_i64().unwrap();
    assert_eq!(floor, since - 1, "an agent of the chat reads nothing from before dave joined");
    assert_eq!(w.op("owner", "may-read-turn", json!("t1")).await, json!(true));
    assert!(w.host.step_details().read("max", "t1").unwrap().is_empty(), "the agents forgot the work from before dave joined");
    let rev = revision(w.listed("owner").await);
    let wider = json!({ "channelId": "g1", "revision": rev, "people": [{ "memberId": owner }, { "memberId": brother }, { "memberId": dave }, { "memberId": carol, "since": "start" }] });
    let (status, body) = w.call("dave", "POST", "/v1/channels/people/set", Some(wider)).await;
    assert_eq!(status, 200, "{body}");
    assert!(texts(&w.page("carol", "g1").await.1).is_empty(), "dave cannot show messages that he cannot read");
    let rev = revision(w.listed("owner").await);
    w.local("agent:channels:set-people", json!({ "channelId": "g1", "revision": rev, "people": [{ "memberId": owner }, { "memberId": brother }, { "memberId": dave }] })).await.expect("carol leaves again");
    w.send("brother", "g1", "after", "welcome dave", json!({})).await;
    assert_eq!(texts(&w.page("dave", "g1").await.1), vec!["welcome dave"]);
    // A person deletes their own message from their computer, and not the message of another person.
    let message = w.page("dave", "g1").await.1["messages"][0]["id"].clone();
    let delete = json!({ "channelId": "g1", "messageId": message });
    let (status, body) = w.call("dave", "POST", "/v1/channels/messages/delete", Some(delete.clone())).await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = w.call("brother", "POST", "/v1/channels/messages/delete", Some(delete)).await;
    assert_eq!(status, 200, "{body}");
    assert!(!texts(&w.page("dave", "g1").await.1).contains(&"welcome dave".to_string()));
    w.send("brother", "g1", "after-2", "welcome dave", json!({})).await;
    assert!(peers["dave"].events("channel-typing").iter().all(|event| event["typing"] == json!(false)), "dave heard no typing from before he joined");

    // Remove the brother: the chat leaves his list, his page, his sends and his typing, and he hears it once.
    let rev = revision(w.listed("owner").await);
    let heard_before = peers["brother"].events("channel-people-changed").len();
    w.local("agent:channels:set-people", json!({ "channelId": "g1", "revision": rev, "people": [{ "memberId": owner }, { "memberId": dave }] })).await.expect("the brother is removed");
    tokio::time::sleep(SETTLE).await;
    assert!(!w.listed("brother").await.iter().any(|channel| channel["id"] == "g1"));
    let (status, body) = w.page("brother", "g1").await;
    assert_eq!(status, 404, "{body}");
    let (status, _) = w.send("brother", "g1", "late", "I am still here", json!({})).await;
    assert_eq!(status, 404, "a removed person who still has the chat open cannot write");
    let (status, _) = w.call("brother", "POST", "/v1/channels/typing", Some(json!({ "channelId": "g1", "typing": true }))).await;
    assert_eq!(status, 404);
    let (got, _) = w.raw("brother", "GET", &format!("/v1/attachments/{file}"), None, "").await;
    assert_eq!(got, 404, "the picture is gone for the brother");
    assert_eq!(peers["brother"].events("channel-people-changed").len(), heard_before + 1, "the brother hears the end once");
    w.local_command(json!({ "type": "send", "operationId": "m9", "channelId": "g1", "text": "private again", "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] })).await.unwrap();
    tokio::time::sleep(SETTLE).await;
    let heard: Vec<String> = peers["brother"].frames.lock().unwrap().iter().map(|frame| frame.to_string()).collect();
    assert!(heard.iter().all(|frame| !frame.contains("private again") && !frame.contains("welcome dave")), "the brother hears no more text");
    assert!(w.started.lock().unwrap().is_empty(), "still no agent was scheduled");
    let (status, _) = w.call("brother", "POST", "/v1/channels/commands", Some(json!({ "type": "send", "operationId": "after", "channelId": "g1", "text": "welcome dave", "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] }))).await;
    assert_eq!(status, 404, "a repeated old send tells a removed person nothing");
    let (status, _) = w.call("admin", "POST", "/v1/channels/delete", Some(json!({ "channelId": "g1" }))).await;
    assert_eq!(status, 404, "an admin who is not in the chat cannot delete it");

    // The chat cannot be left without people, and a person who is not a member of this server cannot be added.
    let rev = revision(w.listed("owner").await);
    assert!(w.local("agent:channels:set-people", json!({ "channelId": "g1", "revision": rev, "people": [] })).await.is_err());
    assert!(w.local("agent:channels:set-people", json!({ "channelId": "g1", "revision": rev, "people": [{ "memberId": "ghost" }] })).await.is_err());
    let (status, _) = w.call("owner", "POST", "/v1/channels/people/set", Some(json!({ "channelId": "g1", "revision": rev, "people": [{ "memberId": "ghost" }] }))).await;
    assert_eq!(status, 400);
    // A person of the chat who is no longer a member of the server does not stop the other changes of the people.
    w.team.members.lock().unwrap().retain(|member| member["id"] != json!(dave));
    let without_dave_as_member = json!({ "channelId": "g1", "revision": rev, "people": [{ "memberId": owner }, { "memberId": dave }, { "memberId": carol }] });
    w.local("agent:channels:set-people", without_dave_as_member).await.expect("carol joins while dave is still listed");
    let with_agent = json!({ "name": "With Max", "title": "", "instructions": "", "members": [{ "agentId": "max" }], "leadAgentId": "max", "people": [{ "memberId": brother }], "talk": "people" });
    w.local_command(json!({ "type": "save", "operationId": "s9", "channelId": "g9", "draft": with_agent })).await.expect("a chat with an agent");
    let caller = Caller { id: brother.clone(), name: None, sender: None, role: TeamRole::Member, from_chrome: false, other_device: false };
    let send = async |operation: &str, extra: Value, closed: Value| {
        let mut command = json!({ "type": "send", "operationId": operation, "channelId": "g9", "text": "hi", "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [], "closedAgentIds": closed });
        for (key, value) in extra.as_object().cloned().unwrap_or_default() {
            command[key] = value;
        }
        AgentRoutes::new(w.host.clone(), w.registry.clone()).channels("command", command, &caller).await.is_ok()
    };
    assert!(send("c1", json!({}), json!(["max"])).await, "people write to people without access to the agent");
    assert!(!send("c2", json!({ "recipientAgentId": "max" }), json!(["max"])).await, "a named agent without access is refused");
    assert!(!send("c3", json!({ "askAgents": true }), json!(["max"])).await, "Ask agents without access is refused");
    assert!(w.started.lock().unwrap().is_empty(), "nothing started");
    assert!(send("c4", json!({ "recipientAgentId": "max" }), json!([])).await, "a person with access asks the agent");
    let _ = (carol, admin, &w.host, &w.api);
}

/// A chat that the owner made before they signed in (the person is `local`) is theirs on the phone after sign-in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chat_made_before_sign_in_is_read_by_the_owner_on_the_phone() {
    let w = world().await;
    let local = json!({ "kind": "member", "id": "local", "name": "You" });
    let draft = json!({ "name": "Old", "title": "", "instructions": "", "members": [], "leadAgentId": null, "people": [{ "memberId": "local", "since": "start" }], "talk": "people" });
    let save = json!({ "type": "save", "operationId": "o1", "channelId": "old", "draft": draft });
    codebot_agent_host::channels::apply::apply(&w.host, save, local.clone(), vec![]).await.expect("the chat is made");
    let send = json!({ "type": "send", "operationId": "o2", "channelId": "old", "text": "from before", "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] });
    codebot_agent_host::channels::apply::apply(&w.host, send, local, vec![]).await.expect("the message is sent");
    // The outsiders still read nothing.
    for who in ["carol", "admin"] {
        assert!(!w.listed(who).await.iter().any(|channel| channel["id"] == "old"), "{who}");
        assert_eq!(w.page(who, "old").await.0, 404, "{who}");
    }
    // The phone of the owner lists the chat and reads it.
    assert!(w.listed("owner").await.iter().any(|channel| channel["id"] == "old"), "the owner lists the old chat");
    let (status, page) = w.page("owner", "old").await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(texts(&page), vec!["from before"]);
    assert_eq!(page["channel"]["people"][0]["memberId"], json!(w.ids["owner"]));
    // The Mac still reads it, and the owner can write from the phone.
    let local_page = w.local("agent:channels:read", json!({ "channelId": "old" })).await.unwrap();
    assert_eq!(texts(&local_page), vec!["from before"]);
    assert_eq!(w.send("owner", "old", "o3", "from the phone", json!({})).await.0, 200);
    assert!(w.started.lock().unwrap().is_empty());
}

impl World {
    async fn accept(&self, invite_id: &str, member_id: &str, email: &str) {
        for invite in self.team.invites.lock().unwrap().iter_mut().filter(|invite| invite["id"] == invite_id) {
            invite["usedAt"] = json!("2026-12-18T00:00:00.000Z");
        }
        self.arrive(member_id, email).await;
    }

    async fn arrive(&self, member_id: &str, email: &str) {
        let mut members = self.team.members.lock().unwrap().clone();
        match members.iter_mut().find(|member| member["id"] == member_id) {
            Some(member) => member["email"] = json!(email),
            None => members.push(json!({ "id": member_id, "username": email, "email": email, "disabled": false })),
        }
        *self.team.members.lock().unwrap() = members;
        self.host.services().host_events().publish("presence", &json!([{}]));
        tokio::time::sleep(SETTLE).await;
    }

    async fn people_of(&self, channel: &str) -> Vec<Value> {
        let id = channel.to_string();
        let channel = self.host.run(move |host| async move { codebot_agent_host::channels::store::store(&host).channel(&id).unwrap() }).await.unwrap();
        channel["people"].as_array().cloned().unwrap_or_default()
    }

    async fn invites(&self, who: &str, body: Value) -> (u16, Value) {
        self.call(who, "POST", "/v1/channels/people/invites", Some(body)).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_person_invited_by_email_joins_the_chat_from_that_moment() {
    let w = world().await;
    let (owner, brother, carol, dave) = (w.ids["owner"].clone(), w.ids["brother"].clone(), w.ids["carol"].clone(), w.ids["dave"].clone());
    let draft = json!({ "name": "Family", "title": "", "instructions": "", "members": [], "leadAgentId": null, "people": [{ "memberId": brother }], "talk": "people" });
    w.local_command(json!({ "type": "save", "operationId": "s1", "channelId": "g1", "draft": draft })).await.expect("the chat");
    w.send("owner", "g1", "m1", "from before", json!({})).await;
    let invite = |email: &str, earlier: bool| json!({ "channelId": "g1", "action": "invite", "email": email, "showEarlier": earlier });

    w.team.offline.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(w.local("agent:channels:invites", invite("ann@example.test", false)).await.unwrap_err().contains("Publish this server first"));
    assert!(w.team.invites.lock().unwrap().is_empty(), "nothing is made and nothing is published");
    w.team.offline.store(false, std::sync::atomic::Ordering::SeqCst);

    let made = w.local("agent:channels:invites", invite(" Ann@Example.test", false)).await.expect("the invitation");
    let first = made["invites"][0].clone();
    assert_eq!((first["email"].as_str(), first["expired"].as_bool()), (Some("ann@example.test"), Some(false)));
    assert!(first["inviteUrl"].as_str().unwrap().starts_with("https://account.example.test/join"));
    {
        let invites = w.team.invites.lock().unwrap();
        assert_eq!((invites[0]["role"].as_str(), invites[0]["email"].as_str()), (Some("member"), Some("ann@example.test")));
    }
    let stored = std::fs::read_to_string(w.host.user_data().join("codebot-chat-invites-v1.json")).unwrap();
    assert!(!stored.contains("https://"), "the link is not kept: {stored}");

    assert_eq!(w.invites("brother", json!({ "channelId": "g1", "action": "list" })).await.0, 403, "a plain member does not see the address");
    assert_eq!(w.invites("brother", invite("x@example.test", false)).await.0, 403);
    assert_eq!(w.invites("admin", json!({ "channelId": "g1", "action": "list" })).await.0, 404, "an admin outside the chat");
    assert_eq!(w.invites("admin", invite("x@example.test", false)).await.0, 404);
    let (status, listed) = w.invites("owner", json!({ "channelId": "g1", "action": "list" })).await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["invites"][0]["email"], "ann@example.test");
    assert!(listed["invites"][0].get("inviteUrl").is_none());

    let again = w.local("agent:channels:invites", invite("ann@example.test", false)).await.unwrap();
    assert_eq!(again["invites"].as_array().unwrap().len(), 1, "a new link replaces the old one");
    let id = again["invites"][0]["inviteId"].as_str().unwrap().to_string();
    assert_eq!(w.team.invites.lock().unwrap().len(), 1, "the old link is revoked");

    w.arrive(&carol, "ann@example.test").await;
    assert_eq!(w.people_of("g1").await.len(), 2, "a member with the address who did not use the invitation does not join");
    w.accept(&id, &carol, "ann@example.test").await;
    let people = w.people_of("g1").await;
    assert_eq!(people[2]["memberId"], json!(carol));
    assert!(people[2]["since"].is_i64(), "from the next message: {people:?}");
    assert!(texts(&w.page("carol", "g1").await.1).is_empty(), "nothing from before");
    w.send("owner", "g1", "m2", "welcome", json!({})).await;
    assert_eq!(texts(&w.page("carol", "g1").await.1), vec!["welcome"]);
    assert_eq!(w.local("agent:channels:invites", json!({ "channelId": "g1", "action": "list" })).await.unwrap(), json!({ "invites": [] }));

    let revision = w.listed("owner").await.iter().find(|channel| channel["id"] == "g1").unwrap()["revision"].clone();
    w.local("agent:channels:set-people", json!({ "channelId": "g1", "revision": revision, "people": [{ "memberId": owner }, { "memberId": brother }] })).await.expect("carol is removed");
    w.arrive(&carol, "ann@example.test").await;
    assert_eq!(w.people_of("g1").await.len(), 2, "a removed person does not come back");
    assert_eq!(w.page("carol", "g1").await.0, 404);

    let full = w.local("agent:channels:invites", invite("dan@example.test", true)).await.unwrap();
    let id = full["invites"][0]["inviteId"].as_str().unwrap().to_string();
    w.accept(&id, &dave, "dan@example.test").await;
    assert_eq!(texts(&w.page("dave", "g1").await.1), vec!["from before", "welcome"], "Show earlier messages was picked");
    assert!(w.local("agent:channels:invites", invite("dan@example.test", false)).await.unwrap_err().contains("already on the server"));
    assert!(w.started.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_invitation_or_an_inviter_who_lost_the_rights_adds_nobody() {
    let w = world().await;
    let (owner, brother, carol, dave) = (w.ids["owner"].clone(), w.ids["brother"].clone(), w.ids["carol"].clone(), w.ids["dave"].clone());
    let plain = json!({ "name": "Agents", "title": "", "instructions": "", "members": [{ "agentId": "max" }], "leadAgentId": "max" });
    w.local_command(json!({ "type": "save", "operationId": "s1", "channelId": "g1", "draft": plain })).await.expect("a chat of agents");
    assert!(w.listed("brother").await.iter().any(|channel| channel["id"] == "g1"), "open to the server");
    let invite = |email: &str| json!({ "channelId": "g1", "action": "invite", "email": email, "showEarlier": false });

    let made = w.local("agent:channels:invites", invite("ann@example.test")).await.expect("the invitation");
    assert_eq!(w.people_of("g1").await, vec![json!({ "memberId": owner, "since": "start" })], "only its people read it now");
    assert!(!w.listed("brother").await.iter().any(|channel| channel["id"] == "g1"));
    let id = made["invites"][0]["inviteId"].as_str().unwrap().to_string();
    let cancelled = w.local("agent:channels:invites", json!({ "channelId": "g1", "action": "cancel", "inviteId": id })).await.unwrap();
    assert_eq!(cancelled, json!({ "invites": [] }));
    assert!(w.team.invites.lock().unwrap().is_empty(), "the link stopped");

    let made = w.local("agent:channels:invites", invite("ann@example.test")).await.unwrap();
    let id = made["invites"][0]["inviteId"].as_str().unwrap().to_string();
    w.team.revoke_invite(&id).await.unwrap();
    w.arrive(&carol, "ann@example.test").await;
    assert_eq!(w.people_of("g1").await.len(), 1, "revoked in the server settings");
    assert_eq!(w.local("agent:channels:invites", json!({ "channelId": "g1", "action": "list" })).await.unwrap(), json!({ "invites": [] }));

    let made = w.local("agent:channels:invites", invite("old@example.test")).await.unwrap();
    let id = made["invites"][0]["inviteId"].as_str().unwrap().to_string();
    let file = w.host.user_data().join("codebot-chat-invites-v1.json");
    std::fs::write(&file, std::fs::read_to_string(&file).unwrap().replace("2999-01-01", "2020-01-01")).unwrap();
    let listed = w.local("agent:channels:invites", json!({ "channelId": "g1", "action": "list" })).await.unwrap();
    assert_eq!((listed["invites"][0]["expired"].as_bool(), listed["invites"][0]["inviteId"].as_str()), (Some(true), Some(id.as_str())));
    w.arrive(&brother, "old@example.test").await;
    assert_eq!(w.people_of("g1").await.len(), 1, "an expired link adds nobody");

    let made = w.local("agent:channels:invites", invite("dan@example.test")).await.unwrap();
    let id = made["invites"].as_array().unwrap().iter().find(|invite| invite["email"] == "dan@example.test").unwrap()["inviteId"].as_str().unwrap().to_string();
    w.team.demoted.lock().unwrap().push(owner.clone());
    w.accept(&id, &dave, "dan@example.test").await;
    assert_eq!(w.people_of("g1").await.len(), 1, "the person who invited is no admin any more");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_people_write_at_the_same_time_and_all_read_one_order() {
    const EACH: usize = 40;
    let w = Arc::new(world().await);
    let names = ["brother", "carol", "dave", "admin"];
    let people: Vec<Value> = names.iter().map(|who| json!({ "memberId": w.ids[*who] })).collect();
    let draft = json!({ "name": "Five", "title": "", "instructions": "", "members": [{ "agentId": "max" }], "leadAgentId": "max", "people": people, "talk": "people" });
    w.local_command(json!({ "type": "save", "operationId": "s1", "channelId": "five", "draft": draft })).await.expect("the chat is saved");
    let mut writers = Vec::new();
    for who in names {
        let w = Arc::clone(&w);
        writers.push(tokio::spawn(async move {
            for index in 0..EACH {
                let operation = format!("{who}-{index}");
                let (status, body) = w.send(who, "five", &operation, &format!("{who} {index}"), json!({})).await;
                assert_eq!(status, 200, "{who} {index}: {body}");
                if index % 5 == 0 {
                    let (status, body) = w.send(who, "five", &operation, &format!("{who} {index}"), json!({})).await;
                    assert_eq!(status, 200, "{who} sends {index} again: {body}");
                }
            }
        }));
    }
    let owner = Arc::clone(&w);
    writers.push(tokio::spawn(async move {
        for index in 0..EACH {
            let command = json!({ "type": "send", "operationId": format!("owner-{index}"), "channelId": "five", "text": format!("owner {index}"), "recipientAgentId": null, "replyToMessageId": null, "attachmentDraftIds": [] });
            owner.local_command(command).await.expect("the owner writes");
        }
    }));
    for writer in writers {
        writer.await.expect("a writer");
    }
    tokio::time::sleep(SETTLE).await;

    let mut first: Option<Vec<String>> = None;
    for who in ["owner", "brother", "carol", "dave", "admin"] {
        let mut seen: Vec<(i64, String)> = Vec::new();
        let mut before: Option<i64> = None;
        loop {
            let mut input = json!({ "channelId": "five" });
            if let Some(before) = before {
                input["beforeSequence"] = json!(before);
            }
            let (status, page) = w.call(who, "POST", "/v1/channels/read", Some(input)).await;
            assert_eq!(status, 200, "{who}: {page}");
            for entry in page["messages"].as_array().unwrap() {
                seen.push((entry["sequence"].as_i64().unwrap(), entry["message"]["text"].as_str().unwrap().to_string()));
            }
            match page["olderCursor"].as_i64() {
                Some(cursor) => before = Some(cursor),
                None => break,
            }
        }
        seen.sort();
        let sequences: Vec<i64> = seen.iter().map(|entry| entry.0).collect();
        let mut unique = sequences.clone();
        unique.dedup();
        assert_eq!(sequences, unique, "{who}: no sequence is double");
        let order: Vec<String> = seen.into_iter().map(|entry| entry.1).collect();
        assert_eq!(order.len(), 5 * EACH, "{who}: no message is lost or double");
        for writer in ["owner", "brother", "carol", "dave", "admin"] {
            let own: Vec<usize> = order.iter().filter_map(|text| text.strip_prefix(&format!("{writer} "))).map(|index| index.parse().unwrap()).collect();
            assert_eq!(own, (0..EACH).collect::<Vec<_>>(), "{who}: the messages of {writer} keep their order");
        }
        match &first {
            Some(first) => assert_eq!(&order, first, "{who} reads the same order as the owner"),
            None => first = Some(order),
        }
    }
    assert!(w.started.lock().unwrap().is_empty(), "200 messages between people started no agent: {:?}", w.started.lock().unwrap());
    let page = w.local("agent:channels:read", json!({ "channelId": "five" })).await.unwrap();
    assert!(page["tasks"].as_array().unwrap().is_empty(), "no agent task");

    let unread = |list: &[Value]| list.iter().find(|channel| channel["id"] == "five").map(|channel| channel["unreadCount"].as_i64().unwrap());
    for who in ["owner", "brother", "carol", "dave", "admin"] {
        assert_eq!(unread(&w.listed(who).await), Some((4 * EACH) as i64), "{who}: the messages of the 4 other people are unread");
    }
    let through = w.page("brother", "five").await.1["throughSequence"].as_i64().unwrap();
    let (status, _) = w.call("brother", "POST", "/v1/channels/commands", Some(json!({ "type": "read", "operationId": "rd-five", "channelId": "five", "throughSequence": through }))).await;
    assert_eq!(status, 200);
    assert_eq!(unread(&w.listed("brother").await), Some(0), "a read counts for the person on each device: the count is of the person");
    assert_eq!(unread(&w.listed("carol").await), Some((4 * EACH) as i64), "a read of one person does not change another person");
}
