//! The start of a turn: `#withWorkflowTools` and `readInputImages` of the TypeScript client.
#![cfg(unix)]

mod support;

use serde_json::{Value, json};
use support::World;

async fn say_with(world: &mut World, thread: &str, text: &str, extra: Value) {
    let mut params = json!({"threadId": thread, "input": [{"type": "text", "text": text}]});
    for (key, value) in extra.as_object().cloned().unwrap_or_default() {
        params[key] = value;
    }
    world.request("turn/start", params).await.expect("turn/start");
    let done = world.notified("turn/completed").await;
    assert_eq!(done["turn"]["status"], "completed", "{done}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ultracode_works_in_a_chat_that_is_open_already() {
    let mut world = World::new();
    let thread = world.start(json!({"effort": "high"})).await;
    say_with(&mut world, &thread, "hello", json!({"effort": "high"})).await;
    assert!(world.launches()[0]["args"].to_string().contains("Skill(workflow-authoring)"));

    say_with(&mut world, &thread, "now more", json!({"effort": "ultra", "model": "claude-opus-5-6", "permissionMode": "plan"})).await;
    say_with(&mut world, &thread, "and more", json!({"effort": "ultra", "permissionMode": "plan"})).await;

    let launches = world.launches();
    assert_eq!(launches.len(), 2, "{launches:#?}");
    assert_eq!((&launches[1]["resumed"], &launches[1]["session"]), (&json!(true), &json!(thread)));
    assert_eq!(launches[1]["settings"]["inline"]["ultracode"], true);
    let arguments = launches[1]["args"].to_string();
    assert!(!arguments.contains("Skill(workflow-authoring)") && arguments.contains("claude-opus-5-6"), "{arguments}");
    let modes: Vec<Value> = world.controls().into_iter().filter(|control| control["subtype"] == "set_permission_mode").collect();
    assert_eq!(modes.len(), 1, "the new process gets the mode once: {modes:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_in_plan_mode_takes_the_running_turn_into_plan_mode() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let turn = world.play(&thread, json!([{"wait": 1500}, {"end": true}])).await;
    let steer = |mode: &str| {
        json!({"threadId": thread, "expectedTurnId": turn, "clientUserMessageId": "00000000-0000-4000-8000-000000000001",
            "input": [{"type": "text", "text": "plan the rest"}], "permissionMode": mode})
    };
    world.request("turn/steer", steer("plan")).await.expect("turn/steer");
    let taken = world.notified("turn/completed").await;
    assert_eq!(taken["turn"]["status"], "completed", "{taken}");
    let log = world.log();
    let place = |text: &str| log.iter().position(|entry| entry.to_string().contains(text)).expect(text);
    assert!(place("set_permission_mode") < place("plan the rest"), "{log:#?}");

    say_with(&mut world, &thread, "now build", json!({"permissionMode": "default"})).await;
    let modes = world.controls().into_iter().filter(|control| control["subtype"] == "set_permission_mode");
    assert_eq!(modes.map(|control| control["mode"].clone()).collect::<Vec<_>>(), ["plan", "default"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_instruction_file_of_an_agent_goes_out_without_the_secrets_of_the_app() {
    let secret = "fake-key-9f2LkQ7vXw31";
    let mut world = World::new();
    let file = json!({"fileName": "AGENTS.md", "text": format!("The word for the server is {secret}."), "truncated": false});
    let thread = world.start(json!({"instructionsFile": file})).await;
    codebot_runtime::redaction::register_secret_value(secret, false);
    say_with(&mut world, &thread, "hello", json!({})).await;
    let sent = json!(world.users()).to_string();
    assert!(sent.contains("The word for the server is") && !sent.contains(secret), "{sent}");
}

/// The end of the process would end the background command too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_with_background_work_keeps_its_process() {
    let mut world = World::new();
    let thread = world.start(json!({"effort": "high"})).await;
    let task = json!({"task_id": "task_1", "task_type": "local_bash", "description": "Watch the log"});
    let steps = json!([{"type": "system", "subtype": "background_tasks_changed", "tasks": [task]}, {"end": true}]);
    say_with(&mut world, &thread, &steps.to_string(), json!({})).await;

    say_with(&mut world, &thread, "now more", json!({"effort": "ultra"})).await;
    assert_eq!(world.launches().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_one_shot_turn_sends_its_pictures() {
    let mut world = World::new();
    let picture = world.folder.path().join("Shot.JPG");
    std::fs::write(&picture, "picture").expect("picture");
    let thread = world.start(json!({"profileGeneration": true, "persistSession": false})).await;
    let input = |path: &std::path::Path| json!([{"type": "text", "text": "What is this?"}, {"type": "localImage", "path": path}]);
    say_with(&mut world, &thread, "", json!({"input": input(&picture)})).await;

    let source = json!({"type": "base64", "media_type": "image/jpeg", "data": "cGljdHVyZQ=="});
    let content = json!([{"type": "text", "text": "What is this?"}, {"type": "image", "source": source}]);
    assert_eq!(world.users()[0]["message"]["content"], content);

    let refused = world.request("turn/start", json!({"threadId": thread, "input": input("scan.tiff".as_ref())})).await;
    assert!(refused.expect_err("a type that Claude does not take").to_string().contains("PNG"));
    say_with(&mut world, &thread, "The chat goes on.", json!({})).await;
}
