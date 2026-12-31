//! The end of a chat's process: `#closeRuntime`, `#endFailedQuery` and `#requeueUnreadSteers` of the TypeScript client.
#![cfg(unix)]

mod support;

use codebot_claude::agent::AgentEvent;
use serde_json::{Value, json};
use std::time::Duration;
use support::{World, alive};

const THREAD: &str = "11111111-2222-4333-8444-555555555555";

fn tasks(tasks: Value) -> Value {
    json!({"type": "system", "subtype": "background_tasks_changed", "tasks": tasks})
}

fn command() -> Value {
    json!({"task_id": "task_1", "task_type": "local_bash", "description": "Watch  the\nlog"})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_whose_start_failed_opens_again_with_the_next_message() {
    let mut world = World::new();
    world.fail_starts(Some("The settings of the CLI are broken."));
    world.resume(THREAD, json!({})).await.expect("the resume does not wait for the process");
    world.until("ended", || world.log().first().is_some_and(|launch| !alive(&launch["pid"]))).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    world.fail_starts(None);

    world.say(THREAD, "hello").await;
    let done = world.notified("turn/completed").await;
    assert_eq!(done["turn"]["status"], "completed");
    assert_eq!(world.launches()[1]["resumed"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_that_claude_did_not_read_comes_back_when_its_process_ends() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let turn = world.play(&thread, json!([{"wait": 400}, {"end": true}, {"wait": 300}, {"exit": 1}])).await;
    world.steer(&thread, &turn, "delivery-1").await;

    assert_eq!(world.notified("turn/completed").await["turn"], json!({"id": turn, "status": "completed"}));
    let unread = world.notified("codebot/unread-steers").await;
    assert_eq!(unread, json!({"threadId": thread, "turnId": turn, "unreadSteers": ["delivery-1"]}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_to_a_stopped_turn_does_not_come_back() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let turn = world.play(&thread, json!([{"wait": 600}, {"exit": 1}])).await;
    world.steer(&thread, &turn, "delivery-1").await;
    world.request("turn/interrupt", json!({"threadId": thread, "turnId": turn})).await.expect("interrupt");

    let done = world.notified("turn/completed").await;
    assert!(done["turn"].get("unreadSteers").is_none(), "{done}");
    let later = world.quiet(Duration::from_millis(300)).await;
    let unread = |event: &AgentEvent| matches!(event, AgentEvent::Notification { method, .. } if method == "codebot/unread-steers");
    assert!(!later.iter().any(unread), "{later:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_work_ends_with_the_process() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    world.play(&thread, json!([tasks(json!([command()])), {"wait": 200}, {"exit": 1}])).await;

    assert_eq!(world.notified("codebot/background-work").await, json!({"threadId": thread, "running": true}));
    let closed = world.notified("codebot/background-work").await;
    assert_eq!(closed, json!({"threadId": thread, "running": false, "closed": true}));
    let done = world.notified("turn/completed").await;
    assert_eq!(done["turn"]["status"], "failed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_question_goes_when_the_process_ends() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let question = json!({
        "subtype": "can_use_tool",
        "tool_name": "AskUserQuestion",
        "tool_use_id": "toolu_1",
        "input": {"questions": [{"question": "Which color?", "header": "Color", "options": [], "multiSelect": false}]},
    });
    world.play(&thread, json!([{"ask": question, "goOn": true}, {"wait": 300}, {"exit": 1}])).await;

    let (id, _) = world.asked("item/tool/requestUserInput").await;
    assert_eq!(world.cancelled().await, id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_that_ends_without_an_error_ends_only_its_chat() {
    let mut world = World::new();
    let other = world.start(json!({})).await;
    let thread = world.start(json!({})).await;
    world.play(&thread, json!([{"wait": 100}, {"exit": 0}])).await;

    let error = world.notified("error").await;
    assert_eq!(error["causeCode"], "provider_exited", "{error}");
    assert_eq!(world.notified("turn/completed").await["turn"]["status"], "failed");
    assert!(world.client.running(), "the other chats go on");
    world.say(&other, "hello").await;
    assert_eq!(world.notified("turn/completed").await["turn"]["status"], "completed");
    world.say(&thread, "hello again").await;
    assert_eq!(world.notified("turn/completed").await["turn"]["status"], "completed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_connection_is_an_error_and_not_a_stop() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let failed = json!({"subtype": "error_during_execution", "is_error": true, "errors": ["The request was aborted: connection lost"]});
    world.play(&thread, json!([{"end": failed}])).await;
    let error = world.notified("error").await;
    assert!(error["message"].as_str().is_some_and(|text| !text.is_empty()), "{error}");
    assert_eq!(world.notified("turn/completed").await["turn"]["status"], "failed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_that_names_an_earlier_turn_is_not_an_error() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let stopped = json!({"subtype": "error_during_execution", "is_error": true, "errors": ["Request was aborted."]});
    world.play(&thread, json!([{"wait": 600}, {"end": stopped}])).await;
    let answer = world.request("turn/interrupt", json!({"threadId": thread, "turnId": "an-earlier-turn"})).await.expect("interrupt");
    assert_eq!(answer, json!({"turnActive": false}));
    assert_eq!(world.notified("turn/completed").await["turn"]["status"], "interrupted");
}

/// Claude stopped its own wait for an app tool (its time limit): the CLI tells it with an MCP notification.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_app_tool_that_claude_gave_up_is_cancelled() {
    let mut world = World::new();
    let tool = json!({"name": "ask_ui", "description": "Asks", "inputSchema": {"type": "object"}});
    let tools = json!([{"type": "namespace", "name": "codebot", "tools": [tool]}]);
    let thread = world.start(json!({"dynamicTools": tools})).await;
    let mcp = |message: Value| json!({"subtype": "mcp_message", "server_name": "codebot", "message": message});
    let call = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "ask_ui", "arguments": {}}});
    let cancel = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7, "reason": "timeout"}});
    world.play(&thread, json!([{"ask": mcp(call), "goOn": true}, {"wait": 200}, {"ask": mcp(cancel)}, {"end": true}])).await;

    let (id, params) = world.asked("item/tool/call").await;
    assert_eq!(params["tool"], "ask_ui");
    assert_eq!(world.cancelled().await, id);
    assert_eq!(world.notified("turn/completed").await["turn"]["status"], "completed");
}
