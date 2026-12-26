//! The hooks of a chat are answered while other requests of the CLI wait.
#![cfg(unix)]

mod support;

use codebot_claude::agent::MemoryHoldLimits;
use serde_json::{Value, json};
use std::time::Duration;
use support::World;

fn hook(callback: &str) -> Value {
    json!({
        "subtype": "hook_callback",
        "callback_id": callback,
        "input": {"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "date"}},
    })
}

fn ask(id: &str, request: Value) -> Value {
    json!({"ask": request, "id": id, "goOn": true})
}

/// Many subagents ask at the same time, and one question for the person stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn many_hooks_are_answered_while_a_permission_question_is_open() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let question = json!({
        "subtype": "can_use_tool",
        "tool_name": "AskUserQuestion",
        "tool_use_id": "toolu_1",
        "input": {"questions": [{"question": "Which color?", "header": "Color", "options": [], "multiSelect": false}]},
    });
    let mut steps = vec![ask("question", question)];
    for index in 0..400 {
        let callback = if index % 2 == 0 { "codebot_command_time" } else { "codebot_external" };
        steps.push(ask(&format!("hook-{index}"), hook(callback)));
    }
    world.play(&thread, Value::Array(steps)).await;
    world.asked("item/tool/requestUserInput").await;
    let answered = world.answer("hook-399").await;
    assert_eq!(answered["subtype"], "success", "{answered}");
    let all = world.log().iter().filter(|entry| entry["to"].as_str().is_some_and(|to| to.starts_with("hook-"))).count();
    assert_eq!(all, 400);
}

/// The check of a tool of another server reads the app's state, which can be slow. It must not hold the other requests of
/// the chat, and its own request stays without permission until the check answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_permission_check_does_not_hold_the_hooks() {
    let world = World::new();
    let (answer, waits) = std::sync::mpsc::channel();
    *world.host.gate.lock().unwrap() = Some(waits);
    let thread = world.start(json!({})).await;
    let tool = json!({"subtype": "can_use_tool", "tool_name": "mcp__other__send", "tool_use_id": "toolu_1", "input": {}});
    world.play(&thread, json!([ask("permission", tool), ask("after", hook("codebot_command_time"))])).await;

    let answered = world.answer("after").await;
    assert_eq!(answered["subtype"], "success", "{answered}");
    assert!(world.log().iter().all(|entry| entry["to"] != json!("permission")), "no answer before the check");

    answer.send(Some("Not for this person.".into())).unwrap();
    let refused = world.answer("permission").await;
    assert_eq!((&refused["response"]["behavior"], &refused["response"]["message"]), (&json!("deny"), &json!("Not for this person.")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_checked_tool_of_another_server_is_allowed() {
    let world = World::new();
    let thread = world.start(json!({})).await;
    let tool = json!({"subtype": "can_use_tool", "tool_name": "mcp__other__send", "tool_use_id": "toolu_1", "input": {"a": 1}});
    world.play(&thread, json!([ask("permission", tool)])).await;
    let allowed = world.answer("permission").await;
    assert_eq!(allowed["response"], json!({"behavior": "allow", "updatedInput": {"a": 1}, "toolUseID": "toolu_1"}));
}

fn tool_hook(tool: &str) -> Value {
    json!({"subtype": "hook_callback", "callback_id": "codebot_external", "input": {"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": {}}})
}

fn quick_hold(world: &World, wait: Duration) {
    world.client.set_memory_hold_limits(MemoryHoldLimits {
        wait,
        check_every: Duration::from_millis(50),
        ..MemoryHoldLimits::default()
    });
}

fn decision(answer: &Value) -> &Value {
    &answer["response"]["hookSpecificOutput"]["permissionDecision"]
}

/// Low memory refuses a new command and a new subagent with the reason; reading a file goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn low_memory_holds_back_new_commands_and_subagents() {
    let world = World::new();
    quick_hold(&world, Duration::from_millis(300));
    *world.host.free_memory.lock().unwrap() = Some(3);
    let thread = world.start(json!({})).await;
    let steps = json!([ask("command", tool_hook("Bash")), ask("subagent", tool_hook("Agent")), ask("read", tool_hook("Read"))]);
    world.play(&thread, steps).await;
    assert_eq!(world.answer("read").await["response"], json!({}));
    for id in ["command", "subagent"] {
        let answer = world.answer(id).await;
        assert_eq!(decision(&answer), "deny", "{answer}");
        let reason = answer["response"]["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or_default();
        assert!(reason.contains("almost out of memory (3% free)"), "{reason}");
    }
}

/// A command that waits starts when the memory is free again, with no permission of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_command_goes_on_when_memory_is_free_again() {
    let world = World::new();
    quick_hold(&world, Duration::from_secs(10));
    *world.host.free_memory.lock().unwrap() = Some(3);
    let thread = world.start(json!({})).await;
    world.play(&thread, json!([ask("command", tool_hook("Bash"))])).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(world.log().iter().all(|entry| entry["to"] != json!("command")), "held");
    *world.host.free_memory.lock().unwrap() = Some(40);
    assert_eq!(world.answer("command").await["response"], json!({}));
}
