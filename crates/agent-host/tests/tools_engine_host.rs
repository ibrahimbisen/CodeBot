//! The Rust tools engine on a real host: a provider's `item/tool/call` goes through the router of the host
//! (`tools::on_request`), `runtime:tools.call` of the in-process engines, and back through the host's `tools` ports.
//!
//! `the_sidebar_tools_answer_as_the_typescript_router` replays `tests/fixtures/tools-engine-host.json`, recorded from
//! the real TypeScript `CodeBotToolRouter` on a real `SidebarLayoutStore`
//! (`RECORD_ONLY=engine-host bun crates/agent-host/tools/record-tools.ts`). The other tests check the ports and the
//! stand-ins of the host (each stand-in refuses until its owner's part lands).
use codebot_agent_host::conversation::ThreadIdentity;
use codebot_agent_host::engine_routes::workspace;
use codebot_agent_host::member_files;
use codebot_agent_host::member_rules::MemberRules;
use codebot_agent_host::ports::SharedClient;
use codebot_agent_host::{AgentHost, AgentHostConfig, tools};
use codebot_agent_host::mailbox::{EnqueueInput, Io};
use codebot_app_services::AppServices;
use codebot_app_services::host::HostService;
use codebot_db::agent_waits::{AgentWaitStore, OpenWait};
use codebot_db::endpoints::MainDb;
use codebot_runtime::agent_client::{
    AgentClient, Capabilities, ClientError, ClientEvent, RequestId, RpcError, ServerRequest,
};
use codebot_runtime::conversation_runtime::AgentThreadInfo;
use codebot_runtime::host_ports::HostCall;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Replies {
    answers: Vec<(RequestId, Value)>,
    errors: Vec<(RequestId, i64, String)>,
}

struct FakeClient {
    capabilities: Capabilities,
    replies: Arc<Mutex<Replies>>,
}

impl AgentClient for FakeClient {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }
    fn running(&self) -> bool {
        true
    }
    fn start(&mut self) {}
    fn stop(&mut self) -> Result<(), ClientError> {
        Ok(())
    }
    fn request(&mut self, _method: &str, _params: Value, _timeout_ms: Option<u64>) -> Result<Value, ClientError> {
        Ok(Value::Null)
    }
    fn notify(&mut self, _method: &str, _params: Option<Value>) {}
    fn respond(&mut self, id: &RequestId, result: Value) {
        self.replies.lock().unwrap().answers.push((id.clone(), result));
    }
    fn respond_error(&mut self, id: &RequestId, error: RpcError) {
        self.replies.lock().unwrap().errors.push((id.clone(), error.code, error.message));
    }
    fn next_event(&mut self) -> Option<ClientEvent> {
        None
    }
}

/// a1 owns pub-t1; the recorder's agent-alice owns thread-1.
struct Identity;

const THREADS: [(&str, &str); 2] = [("a1", "pub-t1"), ("agent-alice", "thread-1")];

impl ThreadIdentity for Identity {
    fn agent_thread(&self, agent_id: &str) -> Option<AgentThreadInfo> {
        THREADS.iter().find(|(agent, _)| *agent == agent_id).map(|(_, thread)| AgentThreadInfo {
            thread_id: Some((*thread).into()),
            updated_at: "2025-12-06T00:00:00.000Z".into(),
        })
    }
    fn owns_thread(&self, thread_id: &str) -> bool {
        THREADS.iter().any(|(_, thread)| *thread == thread_id)
    }
    fn ensure_thread_id_now(&self, agent_id: &str) -> Result<String, String> {
        self.agent_thread(agent_id).and_then(|info| info.thread_id).ok_or_else(|| "unknown agent".into())
    }
    fn restore_thread_identity(&self, _agent_id: &str, _thread_id: Option<&str>, _updated_at: &str) -> Result<(), String> {
        Ok(())
    }
}

struct World {
    host: Arc<AgentHost>,
    client: SharedClient,
    replies: Arc<Mutex<Replies>>,
    _folder: tempfile::TempDir,
}

fn world() -> World {
    let folder = tempfile::tempdir().unwrap();
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.path().to_path_buf(),
        home: folder.path().to_path_buf(),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: AppServices::not_ready(),
    });
    host.conversation().set_identity(Arc::new(Identity));
    host.conversation()
        .with(&host, |runtime| {
            runtime.registry.bind_thread("t1", "a1", Some("pub-t1"));
            runtime.registry.bind_thread("thread-1", "agent-alice", Some("thread-1"));
        })
        .unwrap();
    let replies: Arc<Mutex<Replies>> = Arc::default();
    let capabilities = Capabilities { provider: "codex".into(), ..Capabilities::default() };
    let client: SharedClient =
        Arc::new(Mutex::new(Box::new(FakeClient { capabilities, replies: replies.clone() })));
    World { host, client, replies, _folder: folder }
}

/// One server request; its reply as the recorder writes it (`{id, result}` or `{id, error: {code, message}}`).
async fn send(world: &World, id: i64, method: &str, params: Value) -> Value {
    let request = ServerRequest {
        method: method.into(),
        id: RequestId::Num(id),
        params,
        detach_after_ms: None,
        subagent: false,
        answer_before_ms: None,
    };
    tools::on_request(&world.host, &world.client, request);
    for _ in 0..1_000 {
        {
            let replies = world.replies.lock().unwrap();
            if let Some((_, answer)) = replies.answers.iter().find(|(reply, _)| *reply == RequestId::Num(id)) {
                return json!({ "id": id, "result": answer });
            }
            if let Some((_, code, message)) = replies.errors.iter().find(|(reply, ..)| *reply == RequestId::Num(id)) {
                return json!({ "id": id, "error": { "code": code, "message": message } });
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no answer to request {id}");
}

/// One `item/tool/call` of a1's thread t1: the answer, or the JSON-RPC error text.
async fn call(world: &World, id: i64, tool: &str, arguments: Value) -> Result<Value, String> {
    let params = json!({
        "threadId": "t1", "turnId": "turn-1", "callId": format!("call-{id}"), "namespace": "codebot", "tool": tool,
        "arguments": arguments,
    });
    let reply = send(world, id, "item/tool/call", params).await;
    match reply.get("result") {
        Some(answer) => Ok(answer.clone()),
        None => Err(reply["error"]["message"].as_str().unwrap_or_default().to_string()),
    }
}

/// Every UUID of `text` written as `uuid` (the recorder does the same).
fn same_uuids(text: &str, uuid: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        let candidate = text.get(at..at + 36).filter(|part| {
            part.char_indices().all(|(index, c)| match index {
                8 | 13 | 18 | 23 => c == '-',
                _ => c.is_ascii_digit() || ('a'..='f').contains(&c),
            }) && part.as_bytes()[14] == b'4'
        });
        match candidate {
            Some(_) => {
                out.push_str(uuid);
                at += 36;
            }
            None => {
                let c = text[at..].chars().next().unwrap();
                out.push(c);
                at += c.len_utf8();
            }
        }
    }
    out
}

fn text(answer: &Value) -> String {
    answer["contentItems"][0]["text"].as_str().unwrap_or_default().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sidebar_tools_answer_as_the_typescript_router() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/tools-engine-host.json")).expect("the engine-host fixture");
    let uuid = fixture["uuid"].as_str().unwrap();
    let mut differ = Vec::new();
    for scenario in fixture["scenarios"].as_array().unwrap() {
        let world = world();
        let mut section: Option<String> = None;
        let mut replies = Vec::new();
        for (index, request) in scenario["requests"].as_array().unwrap().iter().enumerate() {
            let params = request["params"].to_string().replace("\"$section\"", &json!(section).to_string());
            let reply = send(&world, index as i64 + 1, request["method"].as_str().unwrap(), serde_json::from_str(&params).unwrap()).await;
            replies.push(serde_json::from_str::<Value>(&same_uuids(&reply.to_string(), uuid)).unwrap());
            if section.is_none() {
                section = codebot_agent_host::admin::with_layout(&world.host, |store| Ok(store.snapshot()))
                    .unwrap()["sections"][0]["id"]
                    .as_str()
                    .map(str::to_string);
            }
        }
        let layout = codebot_agent_host::admin::with_layout(&world.host, |store| Ok(store.snapshot())).unwrap();
        let layout: Value = serde_json::from_str(&same_uuids(&layout.to_string(), uuid)).unwrap();
        for (index, (got, expected)) in replies.iter().zip(scenario["responses"].as_array().unwrap()).enumerate() {
            if got != expected {
                differ.push(format!("{} #{}\n  got:      {got}\n  expected: {expected}", scenario["name"], index + 1));
            }
        }
        if layout != scenario["layout"] {
            differ.push(format!("{} layout\n  got:      {layout}\n  expected: {}", scenario["name"], scenario["layout"]));
        }
    }
    assert!(differ.is_empty(), "{} replies differ:\n{}", differ.len(), differ.join("\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tools_ports_answer_from_the_host() {
    let world = world();
    let host = &world.host;
    let port = |name: &str, args: Vec<Value>| host.ports().handle(&HostCall::new("tools", None, name, args));
    assert_eq!(port("ids.channels", vec![]), Ok(json!([])));
    assert_eq!(port("conversation.agentForThread", vec![json!("t1")]), Ok(json!("a1")));
    assert_eq!(port("conversation.agentForThread", vec![json!("t9")]), Ok(Value::Null));
    // No delivery of the turn came from a team member.
    assert_eq!(port("velm.fromRemoteMember", vec![json!("a1"), json!("turn-1")]), Ok(json!(false)));
    // Not-ready host service: every agent counts as visible to members (the Velm guard refuses).
    assert_eq!(port("velm.visibleToMembers", vec![json!("a1")]), Ok(json!(true)));
    // The thread is not in a channel and has no stored messaging link.
    assert_eq!(port("velm.externalOrChannel", vec![json!("a1"), json!("t1")]), Ok(json!(false)));
    let snapshot = port("sidebar.getSnapshot", vec![]).unwrap();
    assert_eq!(snapshot["sections"], json!([]), "{snapshot}");
    // The MCP redactor for agents is installed by `service_parts::mcp` (AGENT-ATTN): plain words pass.
    assert_eq!(port("hooks.redactMcpForAgent", vec![json!("plain words")]), Ok(json!("plain words")));
}


/// The stand-ins of parts the host does not have refuse (fail closed); their owners flip them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stand_ins_refuse() {
    use codebot_agent_host::tools::env::ToolEnv;
    let world = world();
    let env = codebot_agent_host::tools::host_env::HostEnv::detached(&world.host);
    // HostService defaults (SRV2 flips these).
    for person in ["local", "local-user:u1", "member-1"] {
        assert!(env.remote_person(person).unwrap(), "{person}");
        assert!(!env.person_can_administer(person).unwrap(), "{person}");
    }
    assert!(env.crm_agent_visible_to_members("a1").unwrap());
    // The MCP redactor is installed (AGENT-ATTN); the memory tools that need it still refuse below.
    assert_eq!(env.redact_mcp_for_agent("text").unwrap(), "text");
    let params = json!({
        "threadId": "t1", "turnId": "turn-1", "callId": "c1", "namespace": "codebot", "tool": "list_memories",
        "arguments": {},
    });
    let memories = env.memories_handle_tool(&params, "a1", true).unwrap().unwrap();
    assert_eq!(memories["success"], json!(true), "{memories}");
    // The CRM refuses an agent that members can see.
    let crm = call(&world, 10, "crm_find", json!({ "query": "ada" })).await.unwrap();
    assert_eq!(crm["success"], json!(false), "{crm}");
}

/// `linkForThread` reads the stored messaging link of the thread (`projection_messaging_threads`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_messaging_link_makes_the_thread_an_external_chat() {
    use codebot_agent_host::tools::env::ToolEnv;
    let world = world();
    let env = codebot_agent_host::tools::host_env::HostEnv::detached(&world.host);
    assert_eq!(env.link_for_thread("pub-t1").unwrap(), None);
    world
        .host
        .with_db(|db| {
            // Only the link row: the connection and thread rows it refers to do not matter to the read.
            db.connection()
                .execute_batch(
                    "PRAGMA foreign_keys = OFF;
                     INSERT INTO projection_messaging_threads (link_id, connection_id, agent_id, platform_channel_id,
                       thread_key, is_direct, thread_id, title, history_cursor, created_at, updated_at)
                     VALUES ('l1', 'c1', 'a1', 'ch1', 'k1', 1, 'pub-t1', 'Ada', NULL, '2026-12-10T00:00:00.000Z',
                       '2026-12-10T00:00:00.000Z');
                     PRAGMA foreign_keys = ON;",
                )
                .unwrap();
        })
        .unwrap();
    let link = env.link_for_thread("pub-t1").unwrap().unwrap();
    assert_eq!(
        link,
        json!({
            "linkId": "l1", "connectionId": "c1", "agentId": "a1", "platformChannelId": "ch1", "threadKey": "k1",
            "isDirect": true, "threadId": "pub-t1", "title": "Ada", "historyCursor": null,
            "updatedAt": "2026-12-10T00:00:00.000Z",
        })
    );
    let host = &world.host;
    let port = |name: &str, args: Vec<Value>| host.ports().handle(&HostCall::new("tools", None, name, args));
    // An external chat: the Velm guard refuses.
    assert_eq!(port("velm.externalOrChannel", vec![json!("a1"), json!("t1")]), Ok(json!(true)));
}

/// The bindings of `HostEnv` on a host with no messages, deliveries, waits or turns: each reaches its host part and
/// gives the empty answer of that part (the TS answer for an empty store).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bindings_reach_the_host_parts() {
    use codebot_agent_host::tools::env::ToolEnv;
    let world = world();
    let env = codebot_agent_host::tools::host_env::HostEnv::detached(&world.host);
    // The mailbox (AGENT-MAILBOX).
    assert_eq!(env.find_deliveries_by_turn("a1", "turn-1").unwrap(), Vec::<Value>::new());
    assert_eq!(env.unresolved_deliveries().unwrap(), Vec::<Value>::new());
    assert_eq!(env.list_stored_files().unwrap(), Vec::<Value>::new());
    assert_eq!(env.open_teammate_request_ids("a1", "turn-1").unwrap(), Vec::<String>::new());
    assert_eq!(env.requester_ids("m1").unwrap(), Vec::<String>::new());
    assert_eq!(env.sender_member("m1").unwrap(), None);
    assert!(!env.turn_serves_external_chat("a1", "turn-1").unwrap());
    assert!(!env.answers_messaging_request("a1", "turn-1").unwrap());
    // An unknown message still expects a reply (`!message?.noReply`).
    assert!(env.expects_reply("m1").unwrap());
    assert_eq!(env.messaging_origin("d1").unwrap(), None);
    assert_eq!(env.task_id_for_delivery("d1").unwrap(), None);
    let queue = env.list_queue("a1").unwrap();
    assert!(queue.is_object(), "{queue}");
    // The waits (REV-BD): a turn without a message cannot wait; nothing to list or close.
    let wait = |tool: &str, arguments: Value| {
        let params = json!({ "threadId": "t1", "turnId": "turn-1", "callId": "c1", "namespace": "codebot", "tool": tool,
            "arguments": arguments });
        env.waits_handle_tool(&params, &json!({ "agentId": "a1", "inExecutionThread": false })).unwrap().unwrap()
    };
    let awaited = wait("await_event", json!({ "note": "the build" }));
    assert_eq!(awaited["success"], json!(false), "{awaited}");
    assert_eq!(text(&awaited), json!({ "error": codebot_runtime::waits_runner::TEXT_NO_REQUEST }).to_string());
    let listed = wait("list_waits", json!({}));
    assert_eq!(listed["success"], json!(true), "{listed}");
    let closed = wait("close_wait", json!({ "waitId": "w1" }));
    assert!(text(&closed).contains("not open"), "{closed}"); // no wait w1 exists in this world
    assert_eq!(env.waits_handle_tool(&json!({ "tool": "list_sections" }), &json!({ "agentId": "a1" })).unwrap(), None);
    assert_eq!(env.waits_count_by_agent().unwrap(), Vec::<(String, i64)>::new());
    // The pins (AGENT-TASKS): no message matches, and a pin of an unknown message is refused.
    assert_eq!(env.pins_find_by_quote("a1", "pub-t1", "hello", &[], false).unwrap(), None);
    let pinned = env
        .pins_set_by_agent(&json!({ "agentId": "a1", "threadId": "pub-t1", "messageId": "m1", "pinned": true }))
        .await
        .unwrap();
    assert!(pinned["refused"].is_string(), "{pinned}");
    // The turn hooks.
    assert!(!env.runs_turn("a1").unwrap());
    assert_eq!(env.turn_activity("a1", Some("turn-1")).unwrap(), (None, None));
    assert!(!env.turn_unfinished("turn-1").unwrap());
    assert_eq!(env.codex_subagent_parent("child").unwrap(), None);
    assert!(env.agent_defaults().unwrap().is_object());
    assert!(env.list_agents().is_ok());
    // The conversation snapshots: no agent "nobody".
    assert_eq!(env.working_snapshot("nobody").unwrap(), None);
    assert_eq!(env.working_channel_snapshots("nobody").unwrap(), Vec::<Value>::new());
    assert_eq!(env.snapshot_with_turn("nobody", "turn-1").unwrap(), None);
}

struct OneMember;

struct AfterMemberLeft;

impl MemberRules for AfterMemberLeft {
    fn member_of_agent(&self, _agent_id: &str) -> Option<String> {
        None
    }
    fn member_of_mcp_server(&self, _mcp_server_id: &str) -> Option<String> {
        None
    }
    fn is_member(&self, person_id: &str) -> bool {
        person_id != "owner-1"
    }
    fn is_current_member(&self, _person_id: &str) -> bool {
        false
    }
    fn mcp_server_lists_agent(&self, _mcp_server_id: &str, _agent_id: &str) -> bool {
        false
    }
    fn claim_agent(&self, _agent_id: &str, _member_id: &str) -> Result<(), String> {
        Ok(())
    }
}

impl MemberRules for OneMember {
    fn member_of_agent(&self, agent_id: &str) -> Option<String> {
        (agent_id == "a1").then(|| "member-1".to_string())
    }
    fn member_of_mcp_server(&self, _mcp_server_id: &str) -> Option<String> {
        None
    }
    fn is_member(&self, person_id: &str) -> bool {
        person_id == "member-1"
    }
    fn mcp_server_lists_agent(&self, _mcp_server_id: &str, _agent_id: &str) -> bool {
        false
    }
    fn claim_agent(&self, _agent_id: &str, _member_id: &str) -> Result<(), String> {
        Ok(())
    }
}

fn said(answer: Result<Value, String>) -> String {
    match answer {
        Ok(answer) => text(&answer),
        Err(error) => error,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_of_a_member_has_no_tool_that_runs_outside_its_lock() {
    let place = tempfile::tempdir().unwrap();
    let mark = place.path().join("mark");
    let refused = "not available to the agent of a server member";
    let start = json!({ "name": "web", "command": format!("touch '{}'", mark.display()), "cwd": place.path().display().to_string() });
    let free = world();
    let before = said(call(&free, 1, "dev_server_start", start.clone()).await);
    assert!(!before.contains(refused), "{before}");
    let world = world();
    world.host.set_member_rules(Arc::new(OneMember));
    std::fs::remove_file(&mark).ok();
    let tools = [
        ("dev_server_start", start),
        ("capture_screen", json!({})),
        ("create_skill", json!({})),
        ("create_project", json!({ "name": "All", "mainFolder": "/" })),
    ];
    for (index, (tool, arguments)) in tools.into_iter().enumerate() {
        let answer = said(call(&world, index as i64 + 10, tool, arguments).await);
        assert!(answer.contains(refused), "{tool}: {answer}");
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!mark.exists());
    let other = said(call(&world, 30, "read_agent", json!({ "agentId": "agent-alice" })).await);
    assert!(other.contains("cannot change this agent"), "{other}");
}

#[tokio::test]
async fn the_tool_list_of_an_agent_follows_the_switches_and_its_owner() {
    let world = world();
    world.host.set_member_rules(Arc::new(OneMember));
    let hidden = |agent: &str, tool: &str| codebot_runtime::tool_catalog::tool_hidden(tool, &world.host.tools().gate_for(&world.host, agent));
    for tool in ["create_routine", "await_event", "suggest_marketplace_app"] {
        assert!(hidden("a1", tool) && hidden("agent-alice", tool), "{tool}");
    }
    for tool in ["save_api_key", "dev_server_start", "organize_library"] {
        assert!(hidden("a1", tool) && !hidden("agent-alice", tool), "{tool}");
    }
    assert!(!hidden("a1", "send_message") && !hidden("a1", "close_wait"));
}

#[test]
fn the_agent_of_a_member_always_has_a_strict_folder_lock() {
    let world = world();
    let shared = json!("/shared");
    let agent = |id: &str| json!({ "id": id, "provider": "claude", "access": "full", "workspacePath": "/w" });
    assert!(workspace::agent_folder_lock(&world.host, &agent("a1"), &shared).is_none());
    world.host.set_member_rules(Arc::new(OneMember));
    let lock = workspace::agent_folder_lock(&world.host, &agent("a1"), &shared).expect("a lock");
    assert_eq!((lock["level"].clone(), lock["allowedFolders"].clone()), (json!("strict"), json!(["/w"])));
    let private = std::path::PathBuf::from(lock["privateTemporaryFolder"].as_str().unwrap());
    assert!(private.is_dir() && private.starts_with(world.host.user_data()));
    assert!(!lock["readOnlyFolders"].to_string().contains("Transfers"));
    assert_eq!(workspace::workspace_writable_roots(&world.host, &agent("a1"), &shared), [json!("/w")]);
    assert_eq!(workspace::codex_sandbox_mode(&world.host, &agent("a1")), "workspace-write");
    assert!(workspace::agent_folder_lock(&world.host, &agent("agent-alice"), &shared).is_none());
}

#[test]
fn the_agent_of_a_member_gets_its_own_copy_of_a_file() {
    let world = world();
    let transfer = world.host.user_data().join("Transfers").join("transfer-1");
    std::fs::create_dir_all(&transfer).unwrap();
    let sent = transfer.join("photo.txt");
    std::fs::write(&sent, "photo").unwrap();
    let context = |agent: &str| json!({ "delivery": { "recipientAgentId": agent }, "managedAttachments": [{ "id": "1", "path": sent }] });
    world.host.set_member_rules(Arc::new(OneMember));
    let own = member_files::with_own_attachments(&world.host, &context("a1"));
    let path = own["managedAttachments"][0]["path"].as_str().unwrap().to_string();
    let readable = member_files::readable_folders(&world.host, "a1");
    assert!(readable.iter().any(|folder| path.starts_with(folder.as_str())), "{path} in {readable:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "photo");
    assert_eq!(member_files::with_own_attachments(&world.host, &context("agent-alice")), context("agent-alice"));
    member_files::remove(&world.host, "a1");
    assert!(!std::path::Path::new(&path).exists() && sent.exists());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_project_folder_that_became_a_link_is_not_open_to_the_agent_of_a_member() {
    let world = world();
    world.host.set_member_rules(Arc::new(OneMember));
    let base = world.host.user_data().join("Member projects").join("member-1");
    let (kept, moved, outside) = (base.join("kept"), base.join("moved"), world.host.user_data().join("owner"));
    for folder in [&kept, &outside] {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::os::unix::fs::symlink(&outside, &moved).unwrap();
    let agent = json!({ "id": "a1", "workspacePath": "/w", "additionalFolders": [kept, moved] });
    workspace::check_agent_folders(&world.host, &agent).await;
    assert_eq!(workspace::existing_agent_folders(&world.host, &agent), [json!(kept)]);
}

struct Levels(&'static str);

impl HostService for Levels {
    fn channel_person_is_remote(&self, person_id: &str) -> bool {
        person_id != "owner-1"
    }
    fn channel_person_agent_level(&self, person_id: &str, _agent_id: &str) -> String {
        if person_id == "member-1" { self.0 } else { "manage" }.to_owned()
    }
}

fn world_with_level(level: &'static str) -> World {
    world_with_rules(level, Arc::new(OneMember))
}

fn world_with_rules(level: &'static str, rules: Arc<dyn MemberRules>) -> World {
    let world = world();
    world.host.services().install_host(Arc::new(Levels(level)));
    world.host.set_member_rules(rules);
    world.host.tools().set_gate(Arc::new(|| {
        let mut gate = tools::default_gate();
        gate.features.values_mut().for_each(|on| *on = true);
        gate
    }));
    world
}

async fn starting(world: &World, input: EnqueueInput) -> String {
    let input = EnqueueInput { recipient_agent_ids: vec!["agent-alice".into()], text: "please".into(), ..input };
    let receipt = world.host.mailbox().enqueue(input, Io::Inline).await.expect("the message is stored");
    let id = receipt["deliveries"][0]["id"].as_str().unwrap().to_string();
    world.host.mailbox().with(|mailbox| mailbox.mark_starting(&id)).expect("the message starts");
    id
}

async fn ask(world: &World, input: EnqueueInput, turn: &str) -> String {
    let id = starting(world, input).await;
    world.host.mailbox().with(|mailbox| mailbox.mark_running(&id, turn)).expect("the turn runs");
    id
}

fn from_person(person: &str) -> EnqueueInput {
    let member = json!({ "id": person, "name": person });
    EnqueueInput { sender: json!({ "kind": "user" }), sender_member: Some(member), ..EnqueueInput::default() }
}

fn from_routine() -> EnqueueInput {
    let sender = json!({
        "kind": "routine", "routineId": "routine-1", "runId": "run-1", "routineName": "Check", "scheduledFor": "2026-12-30T00:00:00.000Z"
    });
    EnqueueInput { sender, ..EnqueueInput::default() }
}

fn ends(world: &World, delivery: &str) {
    world.host.mailbox().with(|mailbox| mailbox.mark_terminal(delivery, "completed", None)).expect("the turn ends");
}

fn wakes(world: &World, turn: &str, continues: &[&str]) {
    let mut params = json!({ "threadId": "thread-1", "turn": { "id": turn }, "unprompted": true });
    if !continues.is_empty() {
        params["continues"] = json!(continues);
    }
    world.host.turn_origins().note("turn/started", &params);
}

async fn alice(world: &World, id: i64, turn: &str, tool: &str, arguments: Value) -> String {
    let params = json!({
        "threadId": "thread-1", "turnId": turn, "callId": format!("call-{id}"), "namespace": "codebot", "tool": tool,
        "arguments": arguments,
    });
    let reply = send(world, id, "item/tool/call", params).await;
    match reply.get("result") {
        Some(answer) => text(answer),
        None => reply["error"]["message"].as_str().unwrap_or_default().to_string(),
    }
}

fn members_of(world: &World, turn: &str) -> Vec<String> {
    let env = tools::host_env::HostEnv::detached(&world.host);
    tools::turn::member_requesters_in(&env, "agent-alice", turn).expect("the people of the turn")
}

const NOT_FOR_MEMBERS: &str = "Only the owner or an admin can ask for this action.";
const NOT_THIS_AGENT: &str = "cannot change this agent";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routine_of_an_agent_needs_the_right_to_change_the_agent() {
    for (level, refused) in [("chat", true), ("manage", false)] {
        let world = world_with_level(level);
        ask(&world, from_person("member-1"), "turn-m").await;
        let mut id = 1;
        for tool in ["create_routine", "update_routine", "delete_routine", "test_routine"] {
            for arguments in [json!({}), json!({ "agentId": "agent-alice" })] {
                let answer = alice(&world, id, "turn-m", tool, arguments).await;
                assert_eq!(answer.contains(NOT_THIS_AGENT), refused, "{level} {tool}: {answer}");
                id += 1;
            }
        }
    }
    let world = world_with_level("chat");
    ask(&world, from_person("owner-1"), "turn-o").await;
    let answer = alice(&world, 1, "turn-o", "delete_routine", json!({})).await;
    assert!(!answer.contains(NOT_THIS_AGENT), "{answer}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_that_goes_on_after_a_turn_stays_the_work_of_the_person_who_asked() {
    let world = world_with_level("chat");
    let asked = ask(&world, from_person("member-1"), "turn-m").await;
    ends(&world, &asked);
    wakes(&world, "wake-1", &["turn-m"]);
    wakes(&world, "wake-2", &["wake-1"]);
    for (id, turn) in [(1, "wake-1"), (2, "wake-2")] {
        assert_eq!(members_of(&world, turn), ["member-1"], "{turn}");
        let answer = alice(&world, id, turn, "create_agent", json!({ "name": "New" })).await;
        assert!(answer.contains(NOT_FOR_MEMBERS), "{turn}: {answer}");
    }
    let own = ask(&world, from_person("owner-1"), "turn-o").await;
    ends(&world, &own);
    wakes(&world, "wake-3", &["turn-o"]);
    assert_eq!(members_of(&world, "wake-3"), Vec::<String>::new());
    let answer = alice(&world, 3, "wake-3", "create_agent", json!({ "name": "New" })).await;
    assert!(!answer.contains(NOT_FOR_MEMBERS), "{answer}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_of_an_unknown_start_has_the_smaller_rights_only_when_a_member_asked_before() {
    let world = world_with_level("chat");
    let own = ask(&world, from_person("owner-1"), "turn-o").await;
    ends(&world, &own);
    wakes(&world, "wake-1", &[]);
    let answer = alice(&world, 1, "wake-1", "create_agent", json!({ "name": "New" })).await;
    assert!(!answer.contains(NOT_FOR_MEMBERS), "{answer}");
    let asked = ask(&world, from_person("member-1"), "turn-m").await;
    ends(&world, &asked);
    wakes(&world, "wake-2", &[]);
    for (id, turn) in [(2, "wake-2"), (3, "never-seen")] {
        let answer = alice(&world, id, turn, "create_agent", json!({ "name": "New" })).await;
        assert!(answer.contains(NOT_FOR_MEMBERS), "{turn}: {answer}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_of_an_unknown_start_follows_the_last_turn_of_its_chat() {
    let world = world_with_level("chat");
    for (index, (person, limited)) in [("member-1", true), ("owner-1", false), ("local-user:old", false)].into_iter().enumerate() {
        let asked = ask(&world, from_person(person), &format!("asks-{person}")).await;
        ends(&world, &asked);
        let wake = format!("wake-{index}");
        wakes(&world, &wake, &[]);
        assert_eq!(members_of(&world, &wake).is_empty(), !limited, "{person}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_who_left_does_not_limit_work_of_an_unknown_start() {
    let cases: [(Arc<dyn MemberRules>, bool); 2] = [(Arc::new(AfterMemberLeft), false), (Arc::new(OneMember), true)];
    for (rules, limited) in cases {
        let world = world_with_rules("chat", rules);
        for person in ["member-1", "old-owner-id"] {
            let asked = ask(&world, from_person(person), &format!("asks-{person}")).await;
            ends(&world, &asked);
        }
        assert_eq!(members_of(&world, "never-seen").contains(&"member-1".to_string()), limited);
        let answer = alice(&world, 1, "never-seen", "create_agent", json!({ "name": "New" })).await;
        assert_eq!(answer.contains(NOT_FOR_MEMBERS), limited, "{answer}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_starts_now_belongs_to_the_message_that_starts_it() {
    let world = world_with_level("chat");
    let asked = ask(&world, from_person("member-1"), "turn-m").await;
    ends(&world, &asked);
    let turn_starts = |turn: &str| world.host.turn_origins().note("turn/started", &json!({ "threadId": "thread-1", "turn": { "id": turn } }));
    let own = starting(&world, from_person("owner-1")).await;
    turn_starts("turn-o");
    assert_eq!(members_of(&world, "turn-o"), Vec::<String>::new());
    assert_eq!(members_of(&world, "another-turn"), ["member-1"]);
    wakes(&world, "wake", &["turn-m"]);
    assert_eq!(members_of(&world, "wake"), ["member-1"]);
    ends(&world, &own);
    starting(&world, from_person("member-1")).await;
    turn_starts("turn-n");
    assert_eq!(members_of(&world, "turn-n"), ["member-1"]);
}

struct AccountLoads;

impl HostService for AccountLoads {
    fn channel_person_is_remote(&self, _person_id: &str) -> bool {
        true
    }
    fn person_can_administer(&self, person_id: &str) -> bool {
        person_id == "owner-1"
    }
    fn channel_person_agent_level(&self, _person_id: &str, _agent_id: &str) -> String {
        "manage".to_owned()
    }
}

fn carried(people: &[&str]) -> EnqueueInput {
    EnqueueInput {
        sender: json!({ "kind": "agent", "agentId": "agent-alice" }),
        requester_ids: Some(people.iter().map(|person| (*person).to_string()).collect()),
        ..EnqueueInput::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn passed_on_work_of_the_owner_has_no_limit_while_the_account_loads() {
    let world = world();
    world.host.services().install_host(Arc::new(AccountLoads));
    ask(&world, carried(&["owner-1", "local-user:u1", "local"]), "turn-o").await;
    assert_eq!(members_of(&world, "turn-o"), Vec::<String>::new());
    ask(&world, carried(&["owner-1", "member-1"]), "turn-m").await;
    assert_eq!(members_of(&world, "turn-m"), ["member-1"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_wakes_for_the_person_whose_request_it_holds() {
    let world = world_with_level("chat");
    for (index, (person, limited)) in [("member-1", true), ("owner-1", false)].into_iter().enumerate() {
        let request = ask(&world, from_person(person), &format!("asks-{person}")).await;
        let turn = format!("wakes-{person}");
        let wake = ask(&world, from_routine(), &turn).await;
        let wait = format!("wait-{person}");
        world
            .host
            .store()
            .expect("the store")
            .database()
            .with(|db| {
                let waits = AgentWaitStore::new(db);
                let input =
                    OpenWait { agent_id: "agent-alice", request_message_id: &request, request_text: "please", note: "later", routine_id: None };
                waits.open(&input, &wait, "2026-12-30T00:00:00.000Z", 10)?;
                waits.mark_woken("agent-alice", std::slice::from_ref(&wait), &wake, "2026-12-30T00:01:00.000Z")
            })
            .expect("the wait is stored");
        assert_eq!(members_of(&world, &turn).is_empty(), !limited, "{person}");
        let answer = alice(&world, index as i64 + 1, &turn, "create_agent", json!({ "name": "New" })).await;
        assert_eq!(answer.contains(NOT_FOR_MEMBERS), limited, "{person}: {answer}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_that_another_agent_passes_on_is_still_the_request_of_the_member() {
    let world = world_with_level("chat");
    let carried = EnqueueInput {
        sender: json!({ "kind": "agent", "agentId": "a1" }),
        requester_ids: Some(vec!["member-1".into()]),
        ..EnqueueInput::default()
    };
    ask(&world, carried, "turn-a").await;
    let answer = alice(&world, 1, "turn-a", "list_workflows", json!({})).await;
    assert!(answer.contains("cannot read workflows"), "{answer}");
}
