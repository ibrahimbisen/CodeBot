//! T-TOOLS (`plans/019-project-sharing/06-bug-list.md`), the cases that need the real thread tools and the real
//! mailbox: `message_task`, `close_task`, `start_task`, the thread report and the carried audience record. The share
//! rule is a fake host service; the agent host, its thread store and its mailbox are real.
use codebot_agent_host::store::NewAgentInput;
use codebot_agent_host::threads::tasks::{self, TaskCaller};
use codebot_agent_host::tools::share::REPORT_WITHHELD;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_app_services::host::{HostService, SharedChat};
use codebot_db::endpoints::MainDb;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

const BEN: &str = "ben";
const CAT: &str = "cat";

#[derive(Default)]
struct Rules {
    limited: Vec<String>,
    readable: HashMap<String, Vec<String>>,
    started: Vec<(String, Vec<String>, String)>,
}

#[derive(Clone, Default)]
struct ShareHost(Arc<Mutex<Rules>>);

fn key(chat: SharedChat<'_>) -> String {
    match chat {
        SharedChat::Main => "main".to_string(),
        SharedChat::Task(task) => task.to_string(),
    }
}

impl HostService for ShareHost {
    fn sharing_readers_of(&self, _agent_id: &str, chat: SharedChat<'_>) -> Vec<String> {
        let rules = self.0.lock().unwrap();
        rules.limited.iter().filter(|member| rules.readable.get(*member).is_some_and(|chats| chats.contains(&key(chat)))).cloned().collect()
    }

    fn sharing_can_read(&self, member_id: &str, _agent_id: &str, chat: SharedChat<'_>) -> bool {
        let rules = self.0.lock().unwrap();
        !rules.limited.iter().any(|member| member == member_id)
            || rules.readable.get(member_id).is_some_and(|chats| chats.contains(&key(chat)))
    }

    fn sharing_limited_members(&self, _agent_id: &str) -> Vec<String> {
        self.0.lock().unwrap().limited.clone()
    }

    fn sharing_add_started(&self, agent_id: &str, member_ids: &[String], task_id: &str) {
        self.0.lock().unwrap().started.push((agent_id.to_string(), member_ids.to_vec(), task_id.to_string()));
    }
}

struct World {
    host: Arc<AgentHost>,
    rules: ShareHost,
    agent: String,
    _folder: tempfile::TempDir,
}

async fn open(folder: &Path) -> (Arc<AgentHost>, ShareHost) {
    std::fs::create_dir_all(folder.join("userData")).unwrap();
    std::fs::create_dir_all(folder.join("home")).unwrap();
    let services = AppServices::not_ready();
    let rules = ShareHost::default();
    services.install_host(Arc::new(rules.clone()));
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.join("userData"),
        home: folder.join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services,
    });
    host.run(|host| async move {
        host.store()?;
        host.mailbox().initialize(codebot_agent_host::mailbox::Io::Spawn).await
    })
    .await
    .expect("the agent thread runs")
    .expect("the mailbox starts");
    (host, rules)
}

async fn world() -> World {
    let folder = tempfile::tempdir().unwrap();
    let (host, rules) = open(folder.path()).await;
    let agent = host
        .run(|host| async move {
            let input = NewAgentInput {
                name: "Alpha".into(),
                description: String::new(),
                avatar_seed: json!("seed-1"),
                avatar_hue: Some(Value::Null),
                avatar_color: None,
                project_id: None,
            };
            let created = host.store()?.create_agent(&input, None).await?;
            Ok::<_, codebot_agent_host::error::AgentError>(created["id"].as_str().unwrap_or_default().to_string())
        })
        .await
        .unwrap()
        .unwrap();
    World { host, rules, agent, _folder: folder }
}

fn caller(agent: &str, audience: &[&str], started_by: &[&str]) -> TaskCaller {
    TaskCaller {
        agent_id: agent.to_string(),
        in_execution_thread: false,
        requester_ids: Vec::new(),
        audience_ids: audience.iter().map(|id| id.to_string()).collect(),
        started_by_members: started_by.iter().map(|id| id.to_string()).collect(),
    }
}

fn params(tool: &str, arguments: Value, call: &str) -> Value {
    json!({ "tool": tool, "arguments": arguments, "turnId": "turn-1", "callId": call, "threadId": "thread-x" })
}

async fn run_tool(world: &World, tool: &str, arguments: Value, call: &str, caller: TaskCaller) -> Value {
    let params = params(tool, arguments, call);
    world
        .host
        .run(move |host| async move { tasks::handle_tool(&host, &params, &caller).await })
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

fn answer_text(result: &Value) -> String {
    result["contentItems"][0]["text"].as_str().unwrap_or_default().to_string()
}

async fn settle(host: &Arc<AgentHost>) {
    for _ in 0..4 {
        host.run(|_| async {
            for _ in 0..32 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}

fn messages(world: &World) -> Vec<Value> {
    world.host.mailbox().with(|mailbox| mailbox.state().messages.clone())
}

fn audience_of(world: &World, message_id: &str) -> Option<Vec<String>> {
    world.host.mailbox().with(|mailbox| mailbox.audience_ids(message_id))
}

async fn started_task(world: &World, call: &str, audience: &[&str], started_by: &[&str]) -> String {
    let result = run_tool(world, "start_task", json!({ "title": "Secret title", "brief": "do it" }), call, caller(&world.agent, audience, started_by)).await;
    let text = answer_text(&result);
    let value: Value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("a started task: {text}"));
    value["taskId"].as_str().unwrap_or_else(|| panic!("a task id: {text}")).to_string()
}

fn limit(world: &World, readable: &[(&str, &[&str])]) {
    let mut rules = world.rules.0.lock().unwrap();
    rules.limited = readable.iter().map(|(member, _)| member.to_string()).collect();
    rules.readable = readable.iter().map(|(member, chats)| (member.to_string(), chats.iter().map(|chat| chat.to_string()).collect())).collect();
}

#[tokio::test(flavor = "multi_thread")]
async fn t_tools_7_a_thread_that_a_members_own_message_started_is_recorded_for_that_member_only() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"]), (CAT, &["main"])]);
    let task = started_task(&world, "c1", &[BEN], &[BEN]).await;
    let started = world.rules.0.lock().unwrap().started.clone();
    assert_eq!(started, vec![(world.agent.clone(), vec![BEN.to_string()], task)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn t_tools_10_a_thread_that_the_owner_a_routine_or_an_agent_message_started_is_recorded_for_nobody() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"])]);
    started_task(&world, "c1", &[BEN], &[]).await;
    started_task(&world, "c2", &[], &[]).await;
    assert!(world.rules.0.lock().unwrap().started.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_brief_of_a_started_thread_carries_the_audience_of_the_turn() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"])]);
    let task = started_task(&world, "c1", &[BEN], &[BEN]).await;
    let brief = messages(&world).into_iter().find(|message| message["taskId"] == json!(task)).expect("the brief");
    assert_eq!(audience_of(&world, brief["id"].as_str().unwrap()), Some(vec![BEN.to_string()]));
    assert!(brief.get("audienceIds").is_none(), "the audience is not stored with the message: {brief}");
}

#[tokio::test(flavor = "multi_thread")]
async fn t_tools_6_message_task_to_a_thread_that_a_member_of_the_audience_cannot_read_is_unknown() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"])]);
    let task = started_task(&world, "c1", &[], &[]).await;
    let refused = run_tool(&world, "message_task", json!({ "taskId": task, "text": "more" }), "c2", caller(&world.agent, &[BEN], &[])).await;
    assert_eq!(refused["success"], json!(false));
    assert_eq!(answer_text(&refused), answer_text(&run_tool(&world, "message_task", json!({ "taskId": "nope", "text": "more" }), "c3", caller(&world.agent, &[], &[])).await));
    let before = messages(&world).len();
    let sent = run_tool(&world, "message_task", json!({ "taskId": task, "text": "more" }), "c4", caller(&world.agent, &["owner-only"], &[])).await;
    assert_eq!(sent["success"], json!(true), "{sent}");
    assert_eq!(messages(&world).len(), before + 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thread_that_a_member_of_the_audience_can_read_can_be_messaged_and_carries_the_audience() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"])]);
    let task = started_task(&world, "c1", &[BEN], &[BEN]).await;
    world.rules.0.lock().unwrap().readable.get_mut(BEN).unwrap().push(task.clone());
    let sent = run_tool(&world, "message_task", json!({ "taskId": task, "text": "more" }), "c2", caller(&world.agent, &[BEN], &[])).await;
    assert_eq!(sent["success"], json!(true), "{sent}");
    let last = messages(&world).into_iter().last().unwrap();
    assert_eq!(last["text"], json!("more"));
    assert_eq!(audience_of(&world, last["id"].as_str().unwrap()), Some(vec![BEN.to_string()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn close_task_of_a_thread_that_a_member_of_the_audience_cannot_read_is_unknown() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"])]);
    let task = started_task(&world, "c1", &[], &[]).await;
    let refused = run_tool(&world, "close_task", json!({ "taskId": task }), "c2", caller(&world.agent, &[BEN], &[])).await;
    assert_eq!(refused["success"], json!(false));
    assert!(!answer_text(&refused).contains("Secret title"));
}

async fn complete_briefs(world: &World, task: &str) {
    let task = task.to_string();
    world
        .host
        .run(move |host| async move {
            host.mailbox().with(|mailbox| {
                let briefs: Vec<String> = mailbox
                    .state()
                    .messages
                    .iter()
                    .filter(|message| message["taskId"] == json!(task))
                    .map(|message| message["id"].as_str().unwrap_or_default().to_string())
                    .collect();
                let deliveries: Vec<String> = mailbox
                    .state()
                    .deliveries
                    .iter()
                    .filter(|delivery| briefs.contains(&delivery["messageId"].as_str().unwrap_or_default().to_string()))
                    .map(|delivery| delivery["id"].as_str().unwrap_or_default().to_string())
                    .collect();
                for delivery in deliveries {
                    mailbox.mark_starting(&delivery).expect("starting");
                    mailbox.mark_running(&delivery, "turn-run").expect("running");
                    mailbox.mark_terminal(&delivery, "completed", None).expect("completed");
                }
            });
        })
        .await
        .unwrap();
}

async fn finish(world: &World, task: &str) {
    complete_briefs(world, task).await;
    let record = world
        .host
        .run({
            let (agent, task) = (world.agent.clone(), task.to_string());
            move |host| async move { tasks::require(&host, &agent, &task) }
        })
        .await
        .unwrap()
        .unwrap();
    let (agent, thread) = (world.agent.clone(), record.thread_id.clone());
    world
        .host
        .run(move |host| async move {
            host.conversation()
                .with(&host, |runtime| -> Result<(), String> {
                    runtime.register_task_thread(&agent, &thread)?;
                    runtime.ensure_snapshot(&agent, Some(&thread))?;
                    Ok(())
                })
                .unwrap()
                .unwrap();
        })
        .await
        .unwrap();
    let host = Arc::clone(&world.host);
    world.host.run(move |_| async move {
        host.emit(json!({
        "type": "turn-completed",
        "threadId": record.thread_id,
        "turnId": "turn-report",
        "status": "completed",
        }));
    })
    .await
    .unwrap();
    settle(&world.host).await;
}

fn report_of(world: &World, task: &str) -> Option<Value> {
    messages(world).into_iter().find(|message| message["senderTaskId"] == json!(task))
}

#[tokio::test(flavor = "multi_thread")]
async fn t_tools_8_a_thread_report_into_a_main_chat_that_a_reader_cannot_follow_is_the_fixed_text() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"])]);
    let task = started_task(&world, "c1", &[], &[]).await;
    finish(&world, &task).await;
    let report = report_of(&world, &task).expect("the report");
    assert_eq!(report["text"], json!(REPORT_WITHHELD));
    assert!(!report.to_string().contains("Secret title"), "{report}");
    assert_eq!(report["senderTaskId"], json!(task));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thread_report_keeps_its_text_when_every_reader_of_the_main_chat_reads_the_thread() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"])]);
    let task = started_task(&world, "c1", &[BEN], &[BEN]).await;
    world.rules.0.lock().unwrap().readable.get_mut(BEN).unwrap().push(task.clone());
    finish(&world, &task).await;
    let report = report_of(&world, &task).expect("the report");
    assert_eq!(report["text"], json!("Secret title"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thread_report_with_no_reader_in_the_main_chat_keeps_its_text() {
    let world = world().await;
    limit(&world, &[(BEN, &[])]);
    let task = started_task(&world, "c1", &[], &[]).await;
    finish(&world, &task).await;
    assert_eq!(report_of(&world, &task).expect("the report")["text"], json!("Secret title"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_report_carries_the_audience_of_the_thread() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"]), (CAT, &[])]);
    let task = started_task(&world, "c1", &[BEN], &[]).await;
    finish(&world, &task).await;
    let report = report_of(&world, &task).expect("the report");
    assert_eq!(audience_of(&world, report["id"].as_str().unwrap()), Some(vec![BEN.to_string()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_report_of_a_thread_with_no_record_carries_every_limited_member_of_the_agent() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"]), (CAT, &[])]);
    let task = started_task(&world, "c1", &[BEN], &[]).await;
    let brief = messages(&world).into_iter().find(|message| message["taskId"] == json!(task)).expect("the brief");
    world.host.mailbox().with(|mailbox| mailbox.forget_audience(brief["id"].as_str().unwrap()));
    finish(&world, &task).await;
    let report = report_of(&world, &task).expect("the report");
    let mut carried = audience_of(&world, report["id"].as_str().unwrap()).expect("a record");
    carried.sort();
    assert_eq!(carried, vec![BEN.to_string(), CAT.to_string()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_record_of_a_message_with_no_open_delivery_is_dropped_at_the_next_send() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"])]);
    let first = started_task(&world, "c1", &[BEN], &[BEN]).await;
    let brief = messages(&world).into_iter().find(|message| message["taskId"] == json!(first)).expect("the brief");
    let brief_id = brief["id"].as_str().unwrap().to_string();
    assert!(audience_of(&world, &brief_id).is_some());
    complete_briefs(&world, &first).await;
    started_task(&world, "c2", &[], &[]).await;
    assert_eq!(audience_of(&world, &brief_id), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_audience_is_never_written_to_the_stored_mailbox_file() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"])]);
    started_task(&world, "c1", &[BEN], &[BEN]).await;
    let stored = world
        .host
        .mailbox()
        .with(|mailbox| json!({ "messages": mailbox.state().messages, "deliveries": mailbox.state().deliveries }).to_string());
    assert!(!stored.contains("audienceIds") && !stored.contains(BEN), "{stored}");
}

async fn put_page_in_thread(world: &World, task: &str) {
    world.host.store().unwrap().ensure_thread_id(&world.agent).unwrap();
    let record = world
        .host
        .run({
            let (agent, task) = (world.agent.clone(), task.to_string());
            move |host| async move { tasks::require(&host, &agent, &task) }
        })
        .await
        .unwrap()
        .unwrap();
    let file = world._folder.path().join("page.html");
    std::fs::write(&file, "<p>Secret page</p>").unwrap();
    let staged = world
        .host
        .mailbox()
        .stage_generated_file(
            codebot_agent_host::mailbox::files::GeneratedInput {
                source_path: Some(file.display().to_string()),
                name: Some("page.html".into()),
                mime_type: Some("text/html".into()),
                owner_agent_id: Some(world.agent.clone()),
                owner_thread_id: Some(Some(record.thread_id.clone())),
                ..Default::default()
            },
            codebot_agent_host::mailbox::Io::Spawn,
        )
        .await
        .unwrap();
    let staged_id = staged["id"].as_str().unwrap().to_string();
    let (agent, thread) = (world.agent.clone(), record.thread_id.clone());
    world
        .host
        .run(move |host| async move {
            let mut chat = host
                .conversation()
                .with(&host, |runtime| -> Result<Value, String> {
                    runtime.register_task_thread(&agent, &thread)?;
                    runtime.ensure_snapshot(&agent, Some(&thread))
                })
                .unwrap()
                .unwrap();
            let page = json!({
                "id": "page-1", "author": "assistant", "source": "assistant", "text": "Secret page",
                "status": "completed", "itemType": "visual-reply:page", "attachments": [staged],
                "createdAt": "2026-01-01T00:00:00.000Z",
            });
            chat["messages"].as_array_mut().unwrap().push(page);
            let stored = host
                .mailbox()
                .with(|mailbox| mailbox.persist_generated_attachments_with_conversation(&chat, "attachment.test", &json!({}), &[staged_id]))
                .unwrap();
            chat["revision"] = stored.get("revision").cloned().unwrap_or(Value::Null);
            let thread = thread.clone();
            host.conversation()
                .with(&host, |runtime| {
                    runtime.edit_snapshot(&codebot_runtime::conversation_runtime::Target::Execution(thread), |live| *live = chat.clone())
                })
                .unwrap();
        })
        .await
        .unwrap();
}

fn stored_files(world: &World) -> usize {
    world.host.mailbox().with(|mailbox| mailbox.state().generated_attachments.len())
}

async fn wait_for_report(world: &World, task: &str) -> Value {
    for _ in 0..1000 {
        if let Some(report) = report_of(world, task) {
            return report;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("no report of the thread in 10 seconds");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_pages_of_a_thread_are_copied_into_the_main_chat_when_every_reader_reads_the_thread() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"])]);
    let task = started_task(&world, "c1", &[BEN], &[BEN]).await;
    world.rules.0.lock().unwrap().readable.get_mut(BEN).unwrap().push(task.clone());
    put_page_in_thread(&world, &task).await;
    let before = stored_files(&world);
    finish(&world, &task).await;
    wait_for_report(&world, &task).await;
    assert_eq!(stored_files(&world), before + 1, "the page is copied into the main chat");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_pages_of_a_withheld_thread_are_not_copied_into_the_main_chat() {
    let world = world().await;
    limit(&world, &[(BEN, &["main"])]);
    let task = started_task(&world, "c1", &[], &[]).await;
    put_page_in_thread(&world, &task).await;
    let before = stored_files(&world);
    finish(&world, &task).await;
    let report = wait_for_report(&world, &task).await;
    assert_eq!(stored_files(&world), before, "no copy of the page is made");
    assert_eq!(report["text"], json!(REPORT_WITHHELD));
}
