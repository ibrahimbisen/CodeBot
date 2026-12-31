//! Rust-only checks of the agent delete (`AgentRemoval`), the context methods (`clearAgentContext`,
//! `deleteAgentHistory`, `compactAgentContext`), the message delete (`MessageDeletion`), the duplicate
//! (`DuplicationGate`), `createAgentProfile`, `setMessageReaction` and `withdrawFeedback` on a real host with a real
//! store and database (AGENT-STORE). The TypeScript behaviour they follow is in `src/backend/agent/agent-removal.ts`,
//! `message-deletion.ts` and `src/backend/agent-service.ts`; no TypeScript recording covers them yet, because they
//! need the whole `AgentService`.
use codebot_agent_host::lifecycle::{context, create, duplicate, feedback, profile_save, reaction, removal};
use codebot_agent_host::reads::message_deletion::{self, Access, DeleteInput, Failure, Refusal};
use codebot_agent_host::texts::{Param, text, text_with};
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::tools::ToolError;
use codebot_runtime::tools::net::BoxFuture;
use codebot_runtime::tools::net::feedback::{Feedback, SendResult, SimilarIssue, WithdrawResult};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const AGENT: &str = "agent-11111111-1111-4111-8111-111111111111";

struct World {
    host: Arc<AgentHost>,
    events: Arc<Mutex<Vec<Value>>>,
    _subscription: codebot_app_services::events::Subscription,
}

fn open(folder: &Path) -> World {
    let services = AppServices::not_ready();
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.join("userData"),
        home: folder.join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: services.clone(),
    });
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let sink = events.clone();
    let subscription = services.agent_events().subscribe(move |name, args| {
        if name == "event" {
            sink.lock().unwrap().push(args[0].clone());
        }
    });
    World { host, events, _subscription: subscription }
}

async fn agent(world: &World) -> PathBuf {
    let made = world.host.store().unwrap().get_or_create(AGENT, Some("Ada"), None).await.unwrap();
    PathBuf::from(made["workspacePath"].as_str().unwrap())
}

fn agents_changed(world: &World) -> Vec<Value> {
    world.events.lock().unwrap().iter().filter(|event| event["type"] == "agents-changed").map(|event| event["agents"].clone()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_agent_leaves_the_store_and_its_folder() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    let workspace = agent(&world).await;
    assert!(workspace.is_dir());
    world.host.run(|host| async move { removal::delete_agent(&host, AGENT).await }).await.unwrap().unwrap();
    assert!(!world.host.store().unwrap().has(AGENT));
    assert!(!workspace.exists());
    assert!(!world.host.lifecycle().is_deleting(AGENT));
    assert_eq!(agents_changed(&world).last(), Some(&json!([])));
}

// RP-020: `AgentApiKeys.removeAgent` removes `agent-api-keys/<id>` and `agent-api-keys/.vault/<id>`, nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_agent_takes_its_saved_api_keys_with_it() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let keys = folder.path().join("userData").join("agent-api-keys");
    let other = "agent-22222222-2222-4222-8222-222222222222";
    for path in [keys.join(AGENT), keys.join(".vault").join(AGENT), keys.join(other)] {
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("OPENAI_API_KEY"), "sk-test").unwrap();
    }
    world.host.run(|host| async move { removal::delete_agent(&host, AGENT).await }).await.unwrap().unwrap();
    assert!(!keys.join(AGENT).exists());
    assert!(!keys.join(".vault").join(AGENT).exists());
    assert!(keys.join(other).join("OPENAI_API_KEY").is_file());
    assert!(keys.join(".vault").is_dir());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_saved_api_keys_are_hidden_again_after_a_restart() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    let keys = folder.path().join("userData").join("agent-api-keys").join(AGENT);
    std::fs::create_dir_all(&keys).unwrap();
    std::fs::write(keys.join("SERVICE_KEY"), "plainwordsavedkey7731\n").unwrap();
    let text = "The answer has plainwordsavedkey7731 in it.";
    assert_eq!(codebot_runtime::redaction::redact_text(text), text);
    codebot_agent_host::tools::api_keys::hide_saved_keys(&world.host);
    assert!(!codebot_runtime::redaction::redact_text(text).contains("plainwordsavedkey7731"));
}

// RP-020: `browser.clearAgentSession` - the Electron partition `codebot-browser-agent-<agentBrowserSessionKey(id)>`
// goes; the key is the one TS computes (`sha256(id).slice(0, 32)`). Another agent's partition stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_agent_takes_its_browser_session_with_it() {
    assert_eq!(removal::agent_browser_session_key(AGENT), "2129c54f48af8fe232f1e47a29b47b69");
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let partitions = folder.path().join("userData").join("Partitions");
    let own = partitions.join("codebot-browser-agent-2129c54f48af8fe232f1e47a29b47b69");
    let other = partitions.join("codebot-browser-agent-00000000000000000000000000000000");
    for path in [&own, &other] {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("Cookies"), "test").unwrap();
    }
    world.host.run(|host| async move { removal::delete_agent(&host, AGENT).await }).await.unwrap().unwrap();
    assert!(!own.exists());
    assert!(other.join("Cookies").is_file());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_delete_channel_removes_the_sidebar_place_too() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let result = world.host.run(|host| async move { removal::delete_with_places(&host, AGENT).await }).await.unwrap();
    assert_eq!(result, Ok(Value::Null));
    assert!(!world.host.store().unwrap().has(AGENT));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_delete_of_the_same_agent_waits_for_none() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    world.host.lifecycle().begin_delete(AGENT);
    let refused = world.host.run(|host| async move { removal::ensure_deletable(&host, AGENT) }).await.unwrap();
    assert_eq!(refused.unwrap_err().message, text("error.agent.deletionBusy"));
    world.host.lifecycle().end_delete(AGENT);
    let allowed = world.host.run(|host| async move { removal::ensure_deletable(&host, AGENT) }).await.unwrap();
    assert_eq!(allowed, Ok(()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_context_of_an_unknown_agent_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    let missing = "agent-22222222-2222-4222-8222-222222222222";
    let cleared = world.host.run(move |host| async move { context::clear_agent_context(&host, missing, &[]).await }).await;
    let message = cleared.unwrap().unwrap_err().message;
    assert!(message.contains(missing), "{message}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_without_a_provider_session_cannot_be_compacted() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let compacted = world.host.run(|host| async move { context::compact_agent_context(&host, AGENT).await }).await;
    assert_eq!(compacted.unwrap().unwrap_err().message, text("error.agent.compactContextUnavailable"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_without_a_chat_has_no_history_to_delete() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let deleted = world.host.run(|host| async move { context::delete_agent_history(&host, AGENT).await }).await;
    assert_eq!(deleted.unwrap(), Ok(()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_chat_gets_no_reset_marker() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let cleared = world.host.run(|host| async move { context::clear_agent_context(&host, AGENT, &[]).await }).await;
    assert_eq!(cleared.unwrap(), Ok(()));
    let shown = messages(&world).await;
    assert!(shown.is_empty(), "{shown:?}");
}

/// The messages of the agent's main chat.
async fn messages(world: &World) -> Vec<Value> {
    let snapshot = world
        .host
        .run(|host| async move { host.conversation().with(&host, |runtime| runtime.snapshot(AGENT)) })
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    snapshot.and_then(|snapshot| snapshot["messages"].as_array().cloned()).unwrap_or_default()
}

/// A message of the app in the agent's main chat (the chat gets its thread then).
async fn seed(world: &World) {
    let message = json!({
        "id": "seeded-1",
        "author": "system",
        "source": "system",
        "text": "Seeded.",
        "createdAt": "2026-01-01T00:00:00.000Z",
        "status": "completed",
    });
    world
        .host
        .run(move |host| async move { codebot_agent_host::conversation::append_system_message(&host, AGENT, message, "test.seed") })
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clear_adds_one_reset_marker_and_a_second_clear_none() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    seed(&world).await;
    assert_eq!(messages(&world).await.len(), 1);
    for _ in 0..2 {
        let cleared = world.host.run(|host| async move { context::clear_agent_context(&host, AGENT, &[]).await }).await;
        assert_eq!(cleared.unwrap(), Ok(()));
        let shown = messages(&world).await;
        assert_eq!(shown.len(), 2, "{shown:?}");
        let marker = &shown[1];
        assert_eq!(marker["itemType"], "context-reset");
        assert_eq!(marker["text"], json!(text("status.agent.contextCleared")));
        assert!(marker["id"].as_str().unwrap().starts_with("context-reset-"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_history_empties_the_chat_and_the_preview() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    seed(&world).await;
    world.host.store().unwrap().update_preview(AGENT, "Seeded.").unwrap();
    let before = agents_changed(&world).len();
    let deleted = world.host.run(|host| async move { context::delete_agent_history(&host, AGENT).await }).await;
    assert_eq!(deleted.unwrap(), Ok(()));
    assert!(messages(&world).await.is_empty());
    assert_eq!(world.host.store().unwrap().get(AGENT).unwrap()["preview"], "");
    let changed = agents_changed(&world);
    assert_eq!(changed.len(), before + 1);
    assert_eq!(changed.last().unwrap()[0]["preview"], "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_with_a_chat_is_deleted_with_it() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    let workspace = agent(&world).await;
    seed(&world).await;
    assert!(world.host.store().unwrap().get(AGENT).unwrap()["threadId"].is_string());
    world.host.run(|host| async move { removal::delete_agent(&host, AGENT).await }).await.unwrap().unwrap();
    assert!(!world.host.store().unwrap().has(AGENT));
    assert!(!workspace.exists());
}

fn delete_input(message_id: &str) -> DeleteInput {
    DeleteInput { agent_id: AGENT.into(), message_id: message_id.into(), task_id: None }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_is_deleted_from_the_chat() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    seed(&world).await;
    let access = Access { member_id: None, delete_any: true };
    let missing = world
        .host
        .run(move |host| async move { message_deletion::delete_conversation_message(&host, &delete_input("nope"), access).await })
        .await
        .unwrap();
    assert_eq!(missing, Err(Failure::Refused(Refusal::NotFound)));
    let forbidden = world
        .host
        .run(|host| async move {
            let access = Access { member_id: Some("someone"), delete_any: false };
            message_deletion::delete_conversation_message(&host, &delete_input("seeded-1"), access).await
        })
        .await
        .unwrap();
    assert_eq!(forbidden, Err(Failure::Refused(Refusal::Forbidden)));
    let deleted = world
        .host
        .run(move |host| async move { message_deletion::delete_conversation_message(&host, &delete_input("seeded-1"), access).await })
        .await
        .unwrap();
    assert_eq!(deleted, Ok(()));
    assert!(messages(&world).await.is_empty());
    assert_eq!(Refusal::NotFound.error().message, text("error.backend.messageDeleteNotFound"));
}

// ---------- the messaging part of the delete (MSG-DB's port) ----------

#[derive(Default)]
struct FakeMessaging {
    calls: Mutex<Vec<String>>,
}

impl removal::AgentMessaging for FakeMessaging {
    fn thread_ids_for_agent(&self, agent_id: &str) -> Vec<String> {
        self.calls.lock().unwrap().push(format!("threads {agent_id}"));
        vec!["messaging-thread-1".into()]
    }

    fn delete_for_agent(&self, agent_id: &str) -> Result<Vec<String>, String> {
        self.calls.lock().unwrap().push(format!("delete {agent_id}"));
        Ok(vec!["connection-1".into()])
    }

    fn restore_orchestrator(&self, agent_id: &str, connections: &[String]) -> Result<(), String> {
        self.calls.lock().unwrap().push(format!("restore {agent_id} {}", connections.join(",")));
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_messaging_part_of_the_delete_runs_through_the_port() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let messaging = Arc::new(FakeMessaging::default());
    world.host.lifecycle().set_messaging(messaging.clone());
    world.host.run(|host| async move { removal::delete_agent(&host, AGENT).await }).await.unwrap().unwrap();
    assert_eq!(*messaging.calls.lock().unwrap(), vec![format!("threads {AGENT}"), format!("delete {AGENT}")]);
}

// `tapError`: a later stage fails (here the API key folder cannot go), the agent stays, and it gets its orchestrator
// roles back.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_delete_gives_the_orchestrator_roles_back() {
    use std::os::unix::fs::PermissionsExt;
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let messaging = Arc::new(FakeMessaging::default());
    world.host.lifecycle().set_messaging(messaging.clone());
    let keys = folder.path().join("userData").join("agent-api-keys");
    std::fs::create_dir_all(keys.join(AGENT)).unwrap();
    std::fs::write(keys.join(AGENT).join("OPENAI_API_KEY"), "sk-test").unwrap();
    std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o555)).unwrap();
    let result = world.host.run(|host| async move { removal::delete_agent(&host, AGENT).await }).await.unwrap();
    std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(result.unwrap_err().message, text("error.agent.deleteIncomplete"));
    assert!(world.host.store().unwrap().has(AGENT));
    let calls = messaging.calls.lock().unwrap().clone();
    assert_eq!(calls.last(), Some(&format!("restore {AGENT} connection-1")));
}

// ---------- agent:set-message-reaction ----------

fn reaction(message_id: &str, emoji: Option<&str>) -> reaction::ReactionInput {
    reaction::ReactionInput { agent_id: AGENT.into(), message_id: message_id.into(), emoji: emoji.map(str::to_string) }
}

async fn react(world: &World, input: reaction::ReactionInput) -> Result<(), String> {
    world
        .host
        .run(move |host| async move { reaction::set_message_reaction(&host, &input, None).await })
        .await
        .unwrap()
        .map_err(|error| error.message)
}

fn reaction_on(world: &World, message_id: &str) -> Option<String> {
    world.host.mailbox().with(|mailbox| mailbox.reaction_for(AGENT, message_id, None))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reaction_on_a_message_is_saved_and_taken_back() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    seed(&world).await;
    assert_eq!(react(&world, reaction("seeded-1", Some("👍"))).await, Ok(()));
    assert_eq!(reaction_on(&world, "seeded-1").as_deref(), Some("👍"));
    assert_eq!(react(&world, reaction("seeded-1", None)).await, Ok(()));
    assert_eq!(reaction_on(&world, "seeded-1"), None);
    assert_eq!(react(&world, reaction("nope", Some("👍"))).await, Err(text("error.agent.messageUnavailable")));
    let unknown = reaction::ReactionInput { agent_id: "agent-nobody".into(), ..reaction("seeded-1", Some("👍")) };
    assert!(react(&world, unknown).await.is_err());
}

// ---------- agent:duplicate ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_duplicate_is_placed_after_its_source_and_committed() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let result = world.host.run(|host| async move { duplicate::duplicate_into_layout(&host, AGENT).await }).await.unwrap().unwrap();
    let copy_id = result["agent"]["id"].as_str().unwrap().to_string();
    assert_ne!(copy_id, AGENT);
    let store = world.host.store().unwrap();
    assert!(store.has(AGENT) && store.has(&copy_id));
    assert!(world.host.lifecycle().pending_agents().is_empty());
    assert!(world.host.lifecycle().may_drain(AGENT) && world.host.lifecycle().may_drain(&copy_id));
    let layout = result["layout"].to_string();
    let (source_at, copy_at) = (layout.find(AGENT).unwrap(), layout.find(&copy_id).unwrap());
    assert!(source_at < copy_at, "the copy comes after its source: {layout}");
    let listed = agents_changed(&world).last().cloned().unwrap();
    assert!(listed.as_array().unwrap().iter().any(|agent| agent["id"] == copy_id.as_str()));
    // A second duplication does not wait for the first: its commit gave the lock back.
    let again = world.host.run(|host| async move { duplicate::duplicate_into_layout(&host, AGENT).await }).await.unwrap();
    assert!(again.is_ok());
    assert_eq!(world.host.store().unwrap().list().len(), 3);
}

#[derive(Default)]
struct Owners(std::sync::Mutex<std::collections::HashMap<String, String>>);

impl codebot_agent_host::member_rules::MemberRules for Owners {
    fn member_of_agent(&self, agent_id: &str) -> Option<String> {
        self.0.lock().unwrap().get(agent_id).cloned()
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
    fn claim_agent(&self, agent_id: &str, member_id: &str) -> Result<(), String> {
        self.0.lock().unwrap().entry(agent_id.to_owned()).or_insert(member_id.to_owned());
        Ok(())
    }
}

async fn copied(world: &World, source: &str, member: Option<&str>) -> Value {
    let request =
        duplicate::Request { agent_id: source.to_owned(), operation_id: None, member_id: member.map(str::to_owned) };
    let answer = world.host.run(|host| async move { duplicate::duplicate_requested(&host, &request).await }).await.unwrap().unwrap();
    Value::Object(world.host.store().unwrap().get(answer["agent"]["id"].as_str().unwrap()).unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_copy_that_a_member_makes_has_the_limits_of_an_agent_of_a_member() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    world.host.set_member_rules(Arc::new(Owners::default()));
    let settings = json!({ "agentId": AGENT, "access": "full", "additionalFolders": ["/extra"] });
    world.host.store().unwrap().update_agent(settings.as_object().unwrap(), None).unwrap();
    let of_owner = copied(&world, AGENT, None).await;
    assert_eq!((&of_owner["access"], &of_owner["additionalFolders"]), (&json!("full"), &json!(["/extra"])));
    assert_eq!(world.host.member_of_agent(of_owner["id"].as_str().unwrap()), None);
    let of_member = copied(&world, AGENT, Some("member-1")).await;
    let id = of_member["id"].as_str().unwrap();
    assert_eq!((&of_member["access"], of_member.get("additionalFolders")), (&json!("workspace"), None));
    assert_eq!(world.host.member_of_agent(id).as_deref(), Some("member-1"));
    let own = json!({ "agentId": id, "additionalFolders": ["/own"] });
    world.host.store().unwrap().update_agent(own.as_object().unwrap(), None).unwrap();
    let again = copied(&world, id, Some("member-1")).await;
    assert_eq!(again["additionalFolders"], json!(["/own"]), "the member keeps the folders of the own agent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_project_agent_of_a_member_belongs_to_the_member_when_the_app_first_shows_it() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    world.host.set_member_rules(Arc::new(Owners::default()));
    for (owner, member) in [(Some("member-1"), Some("member-1")), (Some("owner-1"), None), (None, None)] {
        let mut input = json!({ "projectId": "project-1", "name": "Ada", "role": "", "avatarSeed": "seed-1" });
        if let Some(owner) = owner {
            input["ownerId"] = json!(owner);
        }
        let made = world
            .host
            .run(move |host| async move { create::create_project_agent(&host, input.as_object().unwrap()).await })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(world.host.member_of_agent(made["id"].as_str().unwrap()).as_deref(), member, "{owner:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_duplicate_request_that_comes_again_gets_the_first_copy() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let ask = || {
        let payload = json!({ "agentId": AGENT, "operationId": "9b2fca2e-7a7e-4f0b-9f5f-1f3c1d0f5a11" });
        let request = duplicate::parse(&payload).unwrap();
        world.host.run(|host| async move { duplicate::duplicate_requested(&host, &request).await })
    };
    let (first, second) = tokio::join!(ask(), ask());
    let (first, second, third) = (first.unwrap().unwrap(), second.unwrap().unwrap(), ask().await.unwrap().unwrap());
    let copy = first["agent"]["id"].as_str().unwrap();
    assert_eq!((second["agent"]["id"].as_str(), third["agent"]["id"].as_str()), (Some(copy), Some(copy)));
    assert!(third["layout"].to_string().contains(copy));
    assert_eq!(world.host.store().unwrap().list().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_agent_is_not_duplicated() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let result = world.host.run(|host| async move { duplicate::duplicate_into_layout(&host, "agent-nobody").await }).await.unwrap();
    assert!(result.is_err());
    assert_eq!(world.host.store().unwrap().list().len(), 1);
    assert!(world.host.lifecycle().may_drain(AGENT));
}

// ---------- createAgentProfile ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_imported_agent_has_its_owner_before_the_import_can_give_it_routines() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    world.host.set_member_rules(Arc::new(Owners::default()));
    let profile = json!({ "name": "Ada", "description": "Checks", "avatarSeed": "seed-1", "avatarHue": null, "memberId": "member-1" });
    let made = create_profile(&world, profile).await.unwrap();
    assert_eq!(world.host.member_of_agent(made["id"].as_str().unwrap()).as_deref(), Some("member-1"));
    assert_eq!(made["access"], "workspace");
}

async fn create_profile(world: &World, input: Value) -> Result<Value, String> {
    world
        .host
        .run(move |host| async move { create::create_agent_profile(&host, input.as_object().unwrap()).await })
        .await
        .unwrap()
        .map(Value::Object)
        .map_err(|error| error.message)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_profile_agent_is_made_with_its_title() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    let input = json!({ "name": "Scout", "title": "Researcher", "description": "Finds things.", "avatarSeed": "seed-1", "avatarHue": null });
    let agent = create_profile(&world, input).await.unwrap();
    let id = agent["id"].as_str().unwrap();
    assert_eq!((agent["name"].as_str(), agent["title"].as_str()), (Some("Scout"), Some("Researcher")));
    assert!(world.host.store().unwrap().has(id));
    let listed = agents_changed(&world).last().cloned().unwrap();
    assert!(listed.as_array().unwrap().iter().any(|agent| agent["id"] == id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_profile_agent_without_a_hue_is_refused_by_the_store() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    let input = json!({ "name": "Scout", "description": "", "avatarSeed": "seed-1" });
    assert_eq!(create_profile(&world, input).await, Err("Invalid avatar hue.".to_string()));
    assert!(world.host.store().unwrap().list().is_empty());
}

// ---------- agent:withdraw-feedback ----------

#[derive(Default)]
struct FakeFeedback {
    withdrawn: Mutex<Vec<i64>>,
}

impl feedback::AgentFeedback for FakeFeedback {
    fn signed_in(&self) -> bool {
        true
    }

    fn similar<'a>(&'a self, _title: &'a str) -> BoxFuture<'a, Vec<SimilarIssue>> {
        Box::pin(async { Vec::new() })
    }

    fn send<'a>(&'a self, _feedback: &'a Feedback) -> BoxFuture<'a, Result<SendResult, ToolError>> {
        Box::pin(async { Err(ToolError::failed("Not in this test.")) })
    }

    fn withdraw(&self, number: i64) -> BoxFuture<'_, Result<WithdrawResult, ToolError>> {
        self.withdrawn.lock().unwrap().push(number);
        Box::pin(async { Ok(WithdrawResult::Withdrawn) })
    }
}

async fn withdraw(world: &World, message_id: &str) -> Value {
    let input = feedback::WithdrawInput { agent_id: AGENT.into(), message_id: message_id.into() };
    world.host.run(move |host| async move { feedback::withdraw_card(&host, &input).await }).await.unwrap().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sent_report_is_withdrawn_and_its_card_changes() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let card = json!({
        "id": "card-1",
        "author": "system",
        "source": "system",
        "text": text_with("status.agent.feedbackSent", &[("title", Param::Text("Crash on start"))]),
        "createdAt": "2026-01-01T00:00:00.000Z",
        "status": "completed",
        "itemType": "feedback-sent:42",
    });
    world
        .host
        .run(move |host| async move { codebot_agent_host::conversation::append_system_message(&host, AGENT, card, "test.seed") })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(withdraw(&world, "nope").await, json!({ "status": "notFound" }));
    assert_eq!(withdraw(&world, "card-1").await, json!({ "status": "signedOut" }));
    let client = Arc::new(FakeFeedback::default());
    world.host.lifecycle().set_feedback(client.clone());
    assert_eq!(withdraw(&world, "card-1").await, json!({ "status": "withdrawn" }));
    let card = messages(&world).await.into_iter().find(|message| message["id"] == "card-1").unwrap();
    assert_eq!(card["itemType"], "feedback-withdrawn:42");
    assert_eq!(card["text"], text_with("status.agent.feedbackWithdrawn", &[("title", Param::Text("Crash on start"))]));
    assert_eq!(withdraw(&world, "card-1").await, json!({ "status": "withdrawn" }));
    assert_eq!(*client.withdrawn.lock().unwrap(), vec![42]);
    // A second report: both removals are written to the database (each write has its own command id).
    let second = json!({
        "id": "card-2",
        "author": "system",
        "source": "system",
        "text": text_with("status.agent.feedbackSent", &[("title", Param::Text("Slow sync"))]),
        "createdAt": "2026-01-01T00:00:01.000Z",
        "status": "completed",
        "itemType": "feedback-sent:43",
    });
    world
        .host
        .run(move |host| async move { codebot_agent_host::conversation::append_system_message(&host, AGENT, second, "test.seed") })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(withdraw(&world, "card-2").await, json!({ "status": "withdrawn" }));
    let store = world.host.store().unwrap();
    let thread = store.get(AGENT).unwrap()["threadId"].as_str().unwrap().to_string();
    for (number, id) in [(42, "card-1"), (43, "card-2")] {
        let item_type = format!("feedback-withdrawn:{number}");
        let stored = store
            .database()
            .with(|db| codebot_db::conversation_queries::read_messages_of_item_type(db.connection(), AGENT, &thread, &item_type))
            .unwrap();
        assert_eq!(stored.iter().map(|message| message["id"].clone()).collect::<Vec<_>>(), vec![json!(id)], "{item_type}");
    }
}

// ---------- agent:save-profile ----------

const OPERATION: &str = "4b0f6f2e-8f4e-4c55-9a43-2f1d6a1c0b7e";

async fn save_profile(world: &World, value: Value) -> Result<Value, String> {
    let input = profile_save::parse(&value).unwrap();
    world
        .host
        .run(move |host| async move { profile_save::save_profile(&host, &input, None).await })
        .await
        .unwrap()
        .map_err(|error| error.message)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reviewed_profile_is_saved_once_per_operation() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let draft = json!({ "name": "Scout", "title": "Researcher", "description": "Finds things.", "avatarSeed": "seed-2", "avatarHue": null, "sectionId": null });
    let saved = save_profile(&world, json!({ "operationId": OPERATION, "agentId": AGENT, "draft": draft })).await.unwrap();
    assert_eq!((saved["agent"]["name"].as_str(), saved["agent"]["title"].as_str()), (Some("Scout"), Some("Researcher")));
    assert!(saved["layout"].is_object());
    assert!(world.host.lifecycle().profile_may_drain(AGENT));
    let listed = agents_changed(&world).last().cloned().unwrap();
    assert!(listed.as_array().unwrap().iter().any(|agent| agent["name"] == "Scout"));
    // The same operation again gives the saved agent; for another agent it is refused.
    let again = save_profile(&world, json!({ "operationId": OPERATION, "agentId": AGENT, "draft": draft })).await.unwrap();
    assert_eq!(again["agent"]["id"], AGENT);
    let other = save_profile(&world, json!({ "operationId": OPERATION, "agentId": "agent-other", "draft": draft })).await;
    assert_eq!(other, Err(text("error.agent.saveOtherAgent")));
    let gone = json!({ "operationId": "0e5b7d3c-1a2b-4c3d-8e4f-5a6b7c8d9e0f", "agentId": "agent-other", "draft": draft });
    assert_eq!(save_profile(&world, gone).await, Err(text("error.agent.gone")));
}

// ---------- the sidebar at the start ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sidebar_keeps_the_place_of_each_chat_that_still_exists() {
    use codebot_agent_host::admin::sidebar_layout::{Action, SidebarLayoutStore};
    const HIDDEN: &str = "agent-22222222-2222-4222-8222-222222222222";
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    agent(&world).await;
    let agents = world.host.store().unwrap();
    agents.get_or_create(HIDDEN, Some("Eve"), None).await.unwrap();
    agents.set_hidden(HIDDEN, Some("2026-01-01T00:00:00.000Z")).unwrap();
    let owner = || json!({ "kind": "member", "id": "pat", "name": "Pat" });
    for room in ["room-open", "room-archived"] {
        let draft = json!({
            "name": room, "title": room, "instructions": "", "members": [], "leadAgentId": null,
            "people": [{ "memberId": "pat", "since": "start" }], "talk": "people"
        });
        let save = json!({ "type": "save", "operationId": format!("save-{room}"), "channelId": room, "draft": draft });
        codebot_agent_host::channels::apply::apply(&world.host, save, owner(), vec![]).await.unwrap();
    }
    let archive = json!({ "type": "archive", "operationId": "archive", "channelId": "room-archived" });
    codebot_agent_host::channels::apply::apply(&world.host, archive, owner(), vec![]).await.unwrap();

    let user_data = folder.path().join("userData");
    let chats = [AGENT, "agent-gone", "room-archived", HIDDEN, "room-gone", "room-open"].map(str::to_string);
    let mut saved = SidebarLayoutStore::open(&user_data).unwrap();
    saved.mutate(&Action::Create { name: "Work".into(), agent_id: None, parent_id: None }, &chats).unwrap();
    let section = saved.layout().sections[0].id.clone();
    for chat in &chats {
        let place = Action::MoveAgent { agent_id: chat.clone(), section_id: Some(section.clone()), before_agent_id: None };
        saved.mutate(&place, &chats).unwrap();
    }
    let before = saved.snapshot();
    assert_eq!(before["agentOrder"], json!(chats));

    let after = codebot_agent_host::admin::sidebar_layout_snapshot(&world.host).unwrap();
    assert_eq!(after["agentOrder"], json!([AGENT, "room-archived", HIDDEN, "room-open"]));
    assert_eq!(after["agentAssignments"], json!({ AGENT: section, "room-archived": section, HIDDEN: section, "room-open": section }));
    assert_eq!((&after["sections"], &after["order"]), (&before["sections"], &before["order"]));

    // A list without any chat is a list that the app could not read.
    let mut stored = SidebarLayoutStore::open(&user_data).unwrap();
    assert_eq!(stored.reconcile_agents(&[]).unwrap(), (after, false));
}

// ---------- agent:list-installed-skills ----------

struct FakeSkills;

#[async_trait::async_trait]
impl codebot_app_services::skills::SkillService for FakeSkills {
    async fn list_installed_for_chat_tags(
        &self,
        agent_id: &str,
        problems: bool,
    ) -> Result<Vec<Value>, codebot_app_services::ServiceError> {
        Ok(vec![json!({ "name": "pdf", "agentId": agent_id, "problems": problems })])
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_installed_skills_come_from_the_skill_service_with_their_problems() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    let not_ready = codebot_agent_host::lifecycle::list_installed_skills(&world.host, AGENT).await;
    assert!(not_ready.is_err());
    world.host.services().install_skills(Arc::new(FakeSkills));
    let skills = codebot_agent_host::lifecycle::list_installed_skills(&world.host, AGENT).await.unwrap();
    assert_eq!(skills, json!([{ "name": "pdf", "agentId": AGENT, "problems": true }]));
}

// A new agent whose save fails (the bare host has no model to start it with, or no provider to send its first
// message) is removed again, and the sidebar does not keep it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_save_of_a_new_agent_leaves_nothing_behind() {
    let folder = tempfile::tempdir().unwrap();
    let world = open(folder.path());
    let draft = json!({ "name": "Scout", "title": "", "description": "Finds things.", "avatarSeed": "seed-2", "avatarHue": null, "sectionId": null });
    let failed = save_profile(&world, json!({ "operationId": OPERATION, "draft": draft, "initialMessage": "Hello" })).await;
    assert!(failed.is_err());
    assert!(world.host.store().unwrap().list().is_empty());
    let layout = codebot_agent_host::admin::sidebar_layout_snapshot(&world.host).unwrap();
    assert!(!layout.to_string().contains("agent-"), "{layout}");
    let listed = agents_changed(&world).last().cloned().unwrap();
    assert_eq!(listed, json!([]));
}
