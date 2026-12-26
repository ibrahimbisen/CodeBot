//! Many subagents at work send their new steps to the app in groups, not one card change for each message.
#![cfg(unix)]

mod support;

use codebot_claude::agent::AgentEvent;
use serde_json::{Value, json};
use std::time::Duration;
use support::World;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_steps_of_many_subagents_go_out_together() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let mut steps: Vec<Value> = (0..15)
        .map(|agent| {
            let content = json!([{"type": "tool_use", "id": format!("call-{agent}"), "name": "Agent", "input": {"description": "Read the logs"}}]);
            json!({"type": "assistant", "message": {"id": format!("msg-{agent}"), "role": "assistant", "content": content}})
        })
        .collect();
    for step in 0..300 {
        let content = json!([{"type": "text", "text": format!("step {step}")}]);
        let message = json!({"id": format!("child-{step}"), "role": "assistant", "content": content});
        steps.push(json!({"type": "assistant", "parent_tool_use_id": format!("call-{}", step % 15), "message": message}));
    }
    world.play(&thread, Value::Array(steps)).await;

    let updates: Vec<Value> = world
        .quiet(Duration::from_secs(3))
        .await
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::Notification { method, params } if method == "turn/subagents/updated" => Some(params),
            _ => None,
        })
        .collect();
    // 15 starts, each one a change of state, and the steps once each second.
    assert!(updates.len() <= 15 + 5, "{} card changes", updates.len());
    let last = updates.last().expect("a change").to_string();
    assert!(last.contains("step 299") && last.contains("step 285"), "the newest steps arrive: {last}");
}
