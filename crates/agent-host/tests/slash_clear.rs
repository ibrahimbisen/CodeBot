use codebot_agent_host::delivery::{SendMessageInput, clear_command, send_message};
use codebot_agent_host::texts::text;
use codebot_agent_host::threads::service::{StartTaskInput, read_task, start_task};
use codebot_agent_host::threads::tasks;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::turn_lifecycle::complete::slash_command_invocation;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

const AGENT: &str = "agent-22222222-2222-4222-8222-222222222222";

fn open(folder: &Path) -> Arc<AgentHost> {
    AgentHost::new(AgentHostConfig {
        user_data: folder.join("userData"),
        home: folder.join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: AppServices::not_ready(),
    })
}

fn seeded(id: &str) -> Value {
    json!({
        "id": id,
        "author": "system",
        "source": "system",
        "text": "Seeded.",
        "createdAt": "2026-01-01T00:00:00.000Z",
        "status": "completed",
    })
}

fn input(text: &str, task_id: Option<&str>) -> SendMessageInput {
    SendMessageInput {
        agent_id: AGENT.into(),
        text: text.into(),
        client_message_id: Some("client-1".into()),
        task_id: task_id.map(str::to_string),
        ..SendMessageInput::default()
    }
}

async fn main_messages(host: &Arc<AgentHost>) -> Vec<Value> {
    host.run(|host| async move { host.conversation().with(&host, |runtime| runtime.snapshot(AGENT)) })
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .and_then(|snapshot| snapshot["messages"].as_array().cloned())
        .unwrap_or_default()
}

fn no_deliveries(host: &Arc<AgentHost>) -> bool {
    host.mailbox().with(|mailbox| !mailbox.has_unfinished_delivery_outside_tasks(AGENT, true, &[], true))
}

#[test]
fn the_clear_commands_are_found_without_files_only() {
    for typed in ["/clear", " /CLEAR ", "/new", "/reset\n"] {
        assert!(clear_command(typed, false), "{typed}");
        assert!(!clear_command(typed, true), "{typed}");
    }
    for typed in ["/clear now", "clear", "/compact", "/cleared", "please /clear"] {
        assert!(!clear_command(typed, false), "{typed}");
    }
}

#[test]
fn a_slash_command_is_named_for_the_no_answer_text() {
    assert_eq!(slash_command_invocation("/cost"), Some("/cost".into()));
    assert_eq!(slash_command_invocation("  /review the diff "), Some("/review".into()));
    assert_eq!(slash_command_invocation("/a/b"), None);
    assert_eq!(slash_command_invocation("/"), None);
    assert_eq!(slash_command_invocation("hello /cost"), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clear_in_the_main_chat_adds_a_marker_and_makes_no_delivery() {
    let folder = tempfile::tempdir().unwrap();
    let host = open(folder.path());
    host.store().unwrap().get_or_create(AGENT, Some("Ada"), None).await.unwrap();
    host.run(|host| async move { codebot_agent_host::conversation::append_system_message(&host, AGENT, seeded("seeded-1"), "test.seed") })
        .await
        .unwrap()
        .unwrap();
    for _ in 0..2 {
        let receipt = host.run(|host| async move { send_message(&host, input("/clear", None), None, None, false).await }).await.unwrap().unwrap();
        assert_eq!(receipt["deliveries"], json!([]));
        let shown = main_messages(&host).await;
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert_eq!(shown[0]["id"], "seeded-1");
        assert_eq!(shown[1]["itemType"], "context-reset");
        assert_eq!(shown[1]["text"], json!(text("status.agent.contextCleared")));
        assert_eq!(receipt["messageId"], shown[1]["id"]);
    }
    assert!(no_deliveries(&host));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clear_in_a_thread_adds_a_marker_to_that_thread_only() {
    let folder = tempfile::tempdir().unwrap();
    let host = open(folder.path());
    host.store().unwrap().get_or_create(AGENT, Some("Ada"), None).await.unwrap();
    host.run(|host| async move { codebot_agent_host::conversation::append_system_message(&host, AGENT, seeded("main-1"), "test.seed") })
        .await
        .unwrap()
        .unwrap();
    let task = host.run(|host| async move { tasks::create(&host, AGENT, "Velm", "user") }).await.unwrap().unwrap();
    let thread_id = task.thread_id.clone();
    host.run(move |host| async move {
        codebot_agent_host::conversation::append_side_thread_system_message(&host, AGENT, &thread_id, seeded("thread-1"), "test.seed")
    })
    .await
    .unwrap()
    .unwrap();
    let task_id = task.task_id.clone();
    let receipt = host
        .run(move |host| async move { send_message(&host, input("/clear", Some(&task_id)), None, None, false).await })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt["deliveries"], json!([]));
    let task_id = task.task_id.clone();
    let thread = host.run(move |host| async move { read_task(&host, AGENT, &task_id) }).await.unwrap().unwrap();
    let shown = thread["messages"].as_array().cloned().unwrap_or_default();
    assert_eq!(shown.len(), 2, "{shown:?}");
    assert_eq!(shown[0]["id"], "thread-1");
    assert_eq!(shown[1]["itemType"], "context-reset");
    assert_eq!(receipt["messageId"], shown[1]["id"]);
    let main = main_messages(&host).await;
    assert_eq!(main.len(), 1, "the main chat changed: {main:?}");
    assert!(no_deliveries(&host));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_thread_that_starts_with_clear_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let host = open(folder.path());
    host.store().unwrap().get_or_create(AGENT, Some("Ada"), None).await.unwrap();
    let started = host
        .run(|host| async move {
            start_task(
                &host,
                StartTaskInput { agent_id: AGENT.into(), text: "/clear".into(), attachment_draft_ids: None, client_message_id: None, from_other_device: false },
                Value::Null,
                None,
                false,
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(started.unwrap_err().message, text("error.agent.clearNewThread"));
}
