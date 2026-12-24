//! What a chat tells the app besides its text: the plan, the questions and failures of MCP servers, and the subagents of an
//! earlier run of the app.
#![cfg(unix)]

mod support;

use serde_json::{Value, json};
use support::{World, read_json};

const THREAD: &str = "11111111-2222-4333-8444-555555555555";

fn call(id: &str, name: &str, input: Value) -> Value {
    let content = json!([{"type": "tool_use", "id": id, "name": name, "input": input}]);
    json!({"type": "assistant", "message": {"id": format!("msg_{id}"), "role": "assistant", "content": content}})
}

fn result(id: &str, text: &str, extra: Value) -> Value {
    let content = json!([{"type": "tool_result", "tool_use_id": id, "content": text}]);
    json!({"type": "user", "message": {"role": "user", "content": content}, "tool_use_result": extra})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_task_list_of_claude_is_the_plan_of_the_chat() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let steps = json!([
        call("call-1", "TaskCreate", json!({"subject": "Read the log", "activeForm": "Reading the log"})),
        result("call-1", "Task #1 created", json!({"task": {"id": "1"}})),
        call("call-2", "TaskUpdate", json!({"taskId": "1", "status": "in_progress"})),
        {"end": true},
    ]);
    let turn = world.play(&thread, steps).await;

    let plan = |status: &str| {
        let step = json!({"step": "Read the log", "status": status, "activeText": "Reading the log"});
        json!({"threadId": thread, "turnId": turn, "explanation": null, "plan": [step]})
    };
    assert_eq!(world.notified("turn/plan/updated").await, plan("pending"));
    assert_eq!(world.notified("turn/plan/updated").await, plan("inProgress"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_person_answers_the_question_of_an_mcp_server() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let schema = json!({"type": "object", "properties": {"project": {"type": "string"}}});
    let question = json!({
        "subtype": "elicitation",
        "mcp_server_name": "tickets",
        "message": "Which project?",
        "requested_schema": schema,
    });
    let steps = json!([{"ask": question, "id": "ask-1"}, {"ask": question, "id": "ask-2"}, {"ask": question, "id": "ask-3"}, {"end": true}]);
    let turn = world.play(&thread, steps).await;

    let (id, params) = world.asked("mcpServer/elicitation/request").await;
    let expected = json!({
        "threadId": thread,
        "turnId": turn,
        "serverName": "tickets",
        "mode": "form",
        "message": "Which project?",
        "requestedSchema": schema,
        "url": null,
        "elicitationId": null,
    });
    assert_eq!(params, expected);
    world.client.respond(&id, json!({"action": "accept", "content": {"project": "Website", "days": 3, "other": {"a": 1}}, "_meta": null}));
    assert_eq!(world.answer("ask-1").await["response"], json!({"action": "accept", "content": {"project": "Website", "days": 3}}));

    let (id, _) = world.asked("mcpServer/elicitation/request").await;
    world.client.respond(&id, json!({"action": "decline", "content": null}));
    assert_eq!(world.answer("ask-2").await["response"], json!({"action": "decline"}));

    let (id, _) = world.asked("mcpServer/elicitation/request").await;
    world.client.respond_error(&id, -32000, "The card is gone.");
    assert_eq!(world.answer("ask-3").await["response"], json!({"action": "cancel"}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_did_not_start_is_told_with_its_reason() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let servers = json!([{"name": "tickets", "status": "failed"}, {"name": "files", "status": "connected"}, {"name": "wiki", "status": "failed"}]);
    let status = json!({"mcp_status": {"mcpServers": [{"name": "tickets", "status": "failed", "error": "The program was not found."}]}});
    let steps = json!([{"controls": status}, {"type": "system", "subtype": "init", "mcp_servers": servers}, {"end": true}]);
    world.play(&thread, steps).await;

    let failed = |name: &str, error: &str| json!({"name": name, "status": "failed", "error": error});
    assert_eq!(world.notified("mcpServer/startupStatus/updated").await, failed("tickets", "The program was not found."));
    assert_eq!(world.notified("mcpServer/startupStatus/updated").await, failed("wiki", ""));
}

/// Claude leaves out a server for some time after it asked for a sign-in, also when the person signed in since then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_with_a_new_sign_in_is_not_left_out() {
    let world = World::new();
    let file = world.config_directory().join("mcp-needs-auth-cache.json");
    let mark = json!({"timestamp": 1_790_000_000_000_u64});
    std::fs::write(&file, json!({"tickets": mark, "of-the-user": mark}).to_string()).expect("marks");
    world.host.servers.lock().unwrap().push(("tickets".into(), json!({"type": "http", "url": "https://mcp.example.com"})));
    world.start(json!({})).await;
    assert_eq!(read_json(&file), json!({"of-the-user": mark}));
}

/// The person wrote a message instead of an answer: Claude reads what the app says about it, and still plans.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plan_without_an_answer_tells_claude_why() {
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let request = json!({"subtype": "can_use_tool", "tool_name": "ExitPlanMode", "input": {"plan": "1. Read"}, "tool_use_id": "call-1"});
    world.play(&thread, json!([{"ask": request, "id": "ask-1"}, {"end": true}])).await;

    let (id, _) = world.asked("item/tool/requestUserInput").await;
    world.client.respond(&id, json!({"answers": {}, "note": "The user wrote a new message in this chat."}));
    let answer = world.answer("ask-1").await["response"].clone();
    assert_eq!(answer["behavior"], "deny");
    assert_eq!(answer["message"], "The plan is not approved yet. The user wrote a new message in this chat.");
    assert!(!world.controls().iter().any(|control| control["subtype"] == "set_permission_mode"));
}

fn finished_card(turn: &str) -> Value {
    let subagent = json!({
        "id": "call-1",
        "taskId": "task1",
        "title": "Read the logs",
        "agentType": "general-purpose",
        "prompt": "Read",
        "status": "completed",
        "startedAt": "2026-12-01T10:00:00.000Z",
        "endedAt": "2026-12-01T10:01:00.000Z",
        "steps": [],
        "error": null,
    });
    json!({"turnId": turn, "subagents": [subagent]})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subagent_goes_on_in_its_card_after_a_restart_of_the_app() {
    let mut world = World::new();
    world.resume(THREAD, json!({"subagentCards": [finished_card("turn-before")]})).await.expect("resume");
    let task = json!({
        "type": "system",
        "subtype": "task_started",
        "task_id": "task1",
        "tool_use_id": "call-9",
        "task_type": "local_agent",
        "description": "Read the logs",
    });
    let resumes = call("call-9", "SendMessage", json!({"to": "task1", "message": "Go on"}));
    world.play(THREAD, json!([resumes, task, {"end": true}])).await;

    let update = world.notified("turn/subagents/updated").await;
    assert_eq!(update["turnId"], "turn-before");
    assert_eq!((&update["subagents"][0]["id"], &update["subagents"][0]["status"]), (&json!("call-1"), &json!("running")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_transcript_of_a_subagent_opens_after_a_restart_of_the_app() {
    let world = World::new();
    let folder = world.config_directory().join("projects/-work").join(THREAD).join("subagents");
    std::fs::create_dir_all(&folder).expect("folder");
    let content = json!([{"type": "text", "text": "The log has two errors."}]);
    let row = json!({"type": "assistant", "uuid": "row-1", "message": {"role": "assistant", "content": content}});
    std::fs::write(folder.join("agent-task1.jsonl"), format!("{row}\n")).expect("transcript");

    let read = async |task: &str| world.request("codebot/subagents/transcript", json!({"taskId": task})).await;
    let transcript = read("task1").await.expect("the transcript");
    assert!(transcript.to_string().contains("The log has two errors."), "{transcript}");
    assert!(read("task2").await.is_err());
    assert!(read("../agent-task1").await.is_err());
}
