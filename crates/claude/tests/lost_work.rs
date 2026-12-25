//! What the client does when a process ends or goes silent: `releaseThread`, `wakeAfterLostWork`, `#watchStall` and
//! `#awaitHost` of the TypeScript client.
#![cfg(unix)]

mod support;

use codebot_claude::agent::{IdleRelease, StallLimits};
use serde_json::{Value, json};
use std::time::Duration;
use support::{World, alive};

fn quick_stall(world: &World) {
    world.client.set_stall_limits(StallLimits {
        turn: Duration::from_millis(900),
        tool: Duration::from_secs(30),
        check_every: Duration::from_millis(100),
    });
}

fn tasks(tasks: Value) -> Value {
    json!({"type": "system", "subtype": "background_tasks_changed", "tasks": tasks})
}

fn started(id: &str) -> Value {
    json!({"type": "system", "subtype": "task_started", "task_id": id, "task_type": "local_bash", "description": "Watch the log"})
}

/// The app releases a chat after a change of its MCP servers, and opens it again: the new process has the new servers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_released_chat_opens_again_with_the_servers_of_now() {
    let mut world = World::new();
    let crm = json!({"type": "http", "url": "https://crm.example.invalid/mcp", "headers": {"Authorization": "Bearer test"}});
    *world.host.servers.lock().unwrap() = vec![("crm".into(), crm)];
    let thread = world.start(json!({})).await;
    world.say(&thread, "hello").await;
    world.notified("turn/completed").await;
    let first = world.launches()[0].clone();
    assert!(first["mcpConfig"]["body"]["mcpServers"].get("crm").is_some(), "{first}");

    world.host.servers.lock().unwrap().clear();
    world.client.release_thread(&thread, true);
    assert!(!world.runs(&thread));
    world.resume(&thread, json!({})).await.expect("resume");
    world.say(&thread, "again").await;
    world.notified("turn/completed").await;
    let launches = world.launches();
    assert_eq!(launches.len(), 2);
    assert_eq!((&launches[1]["resumed"], &launches[1]["mcpConfig"]), (&json!(true), &Value::Null));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_with_a_new_session_leaves_no_process_behind() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    world.play(&thread, json!([tasks(json!([{"task_id": "task_1"}])), {"end": true}])).await;
    world.notified("turn/completed").await;
    let pid = world.log()[0]["pid"].clone();
    assert!(alive(&pid));

    world.client.release_thread(&thread, false);
    let closed = world.notified("codebot/background-work").await;
    assert_eq!(closed, json!({"threadId": thread, "running": false, "closed": true}));
    world.until("ended", || !alive(&pid)).await;
    let unknown = world.try_say(&thread, "hello").await.expect_err("the session is gone");
    assert!(unknown.to_string().contains("Unknown Claude thread"), "{unknown}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_goes_on_after_a_crash_that_ended_its_background_work() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let task = json!({"task_id": "task_1", "task_type": "local_bash", "description": "Watch  the\nlog"});
    let turn = world.play(&thread, json!([started("task_1"), tasks(json!([task])), {"end": true}, {"wait": 200}, {"exit": 1}])).await;
    world.notified("turn/completed").await;
    let closed = world.next("the end of the work", |event| match event {
        codebot_claude::agent::AgentEvent::Notification { params, .. } if params.get("closed").is_some() => Some(params.clone()),
        _ => None,
    });
    assert_eq!(closed.await, json!({"threadId": thread, "running": false, "closed": true, "lost": true}));

    world.client.wake_after_lost_work(&thread).await.expect("wakes");
    let begun = world.notified("turn/started").await;
    assert_eq!((&begun["unprompted"], &begun["continues"]), (&json!(true), &json!([turn])));
    assert_eq!(world.notified("turn/completed").await["turn"]["status"], "completed");
    let note = world.users()[1]["message"]["content"].as_str().expect("a note").to_string();
    assert!(note.contains("- Background command \"Watch the log\" (task task_1)."), "{note}");
    assert_eq!(world.launches()[1]["resumed"], true);

    world.client.wake_after_lost_work(&thread).await.expect("nothing to do");
    assert_eq!(world.users().len(), 2, "one note for each loss");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_message_goes_before_the_note_about_lost_work() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let task = json!({"task_id": "task_1", "task_type": "local_agent", "description": "Read"});
    world.play(&thread, json!([tasks(json!([task])), {"end": true}, {"wait": 100}, {"exit": 1}])).await;
    world.notified("turn/completed").await;
    world.until("ended", || !world.runs(&thread)).await;

    world.say(&thread, "hello").await;
    world.notified("turn/completed").await;
    world.client.wake_after_lost_work(&thread).await.expect("nothing to do");
    assert_eq!(world.users().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_turn_ends_and_the_next_message_works() {
    let mut world = World::new();
    quick_stall(&world);
    let thread = world.start(json!({})).await;
    let turn = world.play(&thread, json!([{"wait": 60_000}])).await;
    world.steer(&thread, &turn, "delivery-1").await;

    let error = world.notified("error").await;
    assert_eq!(error["causeCode"], "stalled", "{error}");
    let done = world.notified("turn/completed").await;
    assert_eq!(done["turn"], json!({"id": turn, "status": "failed", "unreadSteers": ["delivery-1"]}));
    world.say(&thread, "hello").await;
    assert_eq!(world.notified("turn/completed").await["turn"]["status"], "completed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_waits_for_the_person_is_not_silent() {
    let mut world = World::new();
    quick_stall(&world);
    let thread = world.start(json!({})).await;
    let question = json!({
        "subtype": "can_use_tool",
        "tool_name": "AskUserQuestion",
        "tool_use_id": "toolu_1",
        "input": {"questions": [{"question": "Which color?", "header": "Color", "options": [], "multiSelect": false}]},
    });
    world.play(&thread, json!([{"ask": question}, {"end": true}])).await;
    let (id, _) = world.asked("item/tool/requestUserInput").await;
    world.quiet(Duration::from_millis(2_000)).await;
    assert!(world.runs(&thread), "the turn waits for the person");
    world.client.respond(&id, json!({"answers": {"question-0": {"answers": ["Blue"]}}}));
    assert_eq!(world.notified("turn/completed").await["turn"]["status"], "completed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_tool_has_more_time() {
    let mut world = World::new();
    quick_stall(&world);
    let thread = world.start(json!({})).await;
    let call = json!({"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "sleep 2"}});
    let step = json!({"type": "assistant", "message": {"id": "msg_1", "role": "assistant", "content": [call]}});
    world.play(&thread, json!([step, {"wait": 1_800}, {"end": true}])).await;
    assert_eq!(world.notified("turn/completed").await["turn"]["status"], "completed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chats_without_work_end_their_process_when_memory_is_low() {
    let mut world = World::new();
    let idle = world.start(json!({})).await;
    world.say(&idle, "hello").await;
    world.notified("turn/completed").await;
    let busy = world.start(json!({})).await;
    world.play(&busy, json!([tasks(json!([{"task_id": "task_1"}])), {"end": true}])).await;
    world.notified("turn/completed").await;

    world.client.release_idle_threads();
    assert!(!world.runs(&idle));
    assert!(world.runs(&busy));
    world.say(&idle, "again").await;
    assert_eq!(world.notified("turn/completed").await["turn"]["status"], "completed");
}

fn subagent(id: &str) -> Value {
    json!({"task_id": id, "task_type": "local_agent", "description": "Read the logs"})
}

fn content(user: &Value) -> String {
    user["message"]["content"].to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_instructions_wait_for_background_work() {
    let mut world = World::new();
    let agent = json!({"codebotAgentId": "agent-waits", "developerInstructions": "one"});
    let thread = world.start(agent).await;
    world.play(&thread, json!([tasks(json!([subagent("a1")])), {"end": true}, {"wait": 2_000}, tasks(json!([])), {"reply": "The subagent is done."}])).await;
    world.notified("turn/completed").await;
    let pid = world.log()[0]["pid"].clone();

    let changed = json!({"codebotAgentId": "agent-waits", "developerInstructions": "two"});
    world.resume(&thread, changed).await.expect("resume");
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(alive(&pid), "the process with the subagent goes on");
    assert_eq!(world.launches().len(), 1);

    tokio::time::sleep(Duration::from_millis(2_000)).await;
    world.say(&thread, "hello").await;
    world.until("started with the new instructions", || world.launches().len() == 2 && world.users().len() == 2).await;
    assert!(!content(world.users().last().unwrap()).contains("codebot_lost_background_work"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_folder_does_not_wait_and_the_agent_hears_what_stopped() {
    let mut world = World::new();
    let thread = world.start(json!({"codebotAgentId": "agent-folders"})).await;
    world.play(&thread, json!([tasks(json!([subagent("a2")])), {"end": true}])).await;
    world.notified("turn/completed").await;

    let other = world.folder.path().to_string_lossy().into_owned();
    world.resume(&thread, json!({"codebotAgentId": "agent-folders", "cwd": other})).await.expect("resume");
    world.say(&thread, "hello").await;
    let warning = world.notified("warning").await;
    assert!(warning["message"].as_str().unwrap().contains("Read the logs"), "{warning}");
    world.notified("turn/completed").await;
    assert!(content(world.users().last().unwrap()).contains("SendMessage to 'a2'"));
}

/// A change of the account ends the client and its processes; the chat goes on in a new session of another one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_session_of_a_new_client_can_resume_the_old_subagents() {
    let mut world = World::new();
    let thread = world.start(json!({"codebotAgentId": "agent-account"})).await;
    world.play(&thread, json!([tasks(json!([subagent("a3")])), {"end": true}])).await;
    world.notified("turn/completed").await;
    let project = world.config_directory().join("projects/-work");
    let old = project.join(&thread).join("subagents");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("agent-a3.jsonl"), "{}\n").unwrap();
    std::fs::write(old.join("agent-a3.meta.json"), "{}").unwrap();

    world.client.stop().await;
    world.restart();
    let next = world.start(json!({"codebotAgentId": "agent-account"})).await;
    world.say(&next, "hello").await;
    world.notified("turn/completed").await;

    let note = content(world.users().last().unwrap());
    assert!(note.contains("SendMessage to 'a3'"), "{note}");
    let carried = project.join(&next).join("subagents");
    assert!(carried.join("agent-a3.jsonl").is_file() && carried.join("agent-a3.meta.json").is_file(), "{carried:?}");

    world.say(&next, "again").await;
    world.notified("turn/completed").await;
    assert!(!content(world.users().last().unwrap()).contains("codebot_lost_background_work"), "told once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_process_that_ends_stops_no_work() {
    let mut world = World::new();
    let quiet = Duration::from_millis(500);
    world.client.set_idle_release(IdleRelease { after_turn: quiet, own_turn: quiet, check_every: Duration::from_millis(50) });
    let thread = world.start(json!({"codebotAgentId": "agent-idle"})).await;
    world.play(&thread, json!([tasks(json!([subagent("a4")])), {"end": true}, {"wait": 300}, tasks(json!([]))])).await;
    world.notified("turn/completed").await;
    world.until("the idle process ended", || !world.runs(&thread)).await;

    world.say(&thread, "hello").await;
    world.notified("turn/completed").await;
    assert_eq!(world.launches().len(), 2);
    assert!(!content(world.users().last().unwrap()).contains("codebot_lost_background_work"));
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_old_subagents_follow_the_agent_to_a_folder_with_an_accent() {
    let mut world = World::new();
    let thread = world.start(json!({"codebotAgentId": "agent-accent"})).await;
    world.play(&thread, json!([tasks(json!([subagent("a5")])), {"end": true}])).await;
    world.notified("turn/completed").await;
    let projects = world.config_directory().join("projects");
    let old = projects.join("-work").join(&thread).join("subagents");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("agent-a5.jsonl"), "{}\n").unwrap();

    let folder = world.folder.path().join("Mu\u{308}ll");
    std::fs::create_dir(&folder).unwrap();
    world.resume(&thread, json!({"codebotAgentId": "agent-accent", "cwd": folder})).await.expect("resume");
    world.say(&thread, "hello").await;
    world.notified("turn/completed").await;

    let carried = |project: &str| projects.join(project).join(&thread).join("subagents/agent-a5.jsonl").is_file();
    let names = std::fs::read_dir(&projects).unwrap().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned());
    let found: Vec<String> = names.filter(|name| name != "-work" && carried(name)).collect();
    assert!(found.len() == 1 && found[0].ends_with("-M-ll"), "{found:?}");
}
