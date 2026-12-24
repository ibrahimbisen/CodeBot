//! What the client does when a process ends or goes silent: `releaseThread`, `wakeAfterLostWork`, `#watchStall` and
//! `#awaitHost` of the TypeScript client.
#![cfg(unix)]

mod support;

use codebot_claude::agent::StallLimits;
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
