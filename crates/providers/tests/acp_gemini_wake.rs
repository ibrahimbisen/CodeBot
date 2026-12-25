//! Work of Gemini (the Antigravity CLI) that goes on after its prompt ended: commands, subagents and timers. Written after
//! `scripts/antigravity-background-command-e2e.ts` and `scripts/antigravity-steer-e2e.ts`.
#[path = "support/acp_world.rs"]
mod acp_world;

use acp_world::{World, answers, text, world_with};
use codebot_providers::acp_facade::{FacadeEvent, FacadeOptions};
use codebot_providers::acp_flavor::Flavor;
use codebot_providers::acp_gemini::GeminiOptions;
use codebot_providers::codex::ClientError;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);
const NOTE: &str = "<codebot_background_wake>";

/// The agent's list of its sessions: the session changed at `at`.
fn changed_at(at: u32) -> Value {
    json!({"result": {"sessions": [{"sessionId": "s1", "cwd": "/w", "updatedAt": format!("2026-12-24T20:00:{at:02}Z")}]}})
}

/// A current CLI. `list`: its answers to `session/list`, the last one for all later requests.
fn gemini(list: Value) -> World {
    let capabilities = json!({"loadSession": true, "sessionCapabilities": {"resume": {}, "close": {}, "list": {}}});
    let agent = json!({
        "initialize": {"result": {"protocolVersion": 1, "agentCapabilities": capabilities, "agentInfo": {"name": "agy", "version": "1.5.16"}}},
        "session/resume": {"result": {}},
        "session/list": list,
    });
    let gemini = GeminiOptions {
        app_data: std::env::temp_dir().join("codebot-no-gemini"),
        uses_key: false,
        account: None,
        settings_unreadable: String::new(),
    };
    let (provider, label) = ("antigravity".to_string(), "Gemini".to_string());
    world_with(Flavor::Antigravity, FacadeOptions { provider, label, gemini: Some(gemini), ..FacadeOptions::default() }, answers(agent))
}

/// Starts a turn. `own_chat`: the chat of the agent itself, not a run of a routine.
async fn start(world: &World, own_chat: bool) -> String {
    let input = json!([{"type": "text", "text": "Build it."}]);
    let params = json!({"threadId": "s1", "input": input, "wakeAfterCommands": own_chat});
    let answer = world.facade.request("turn/start", &params).await.unwrap();
    answer["turn"]["id"].as_str().unwrap().to_string()
}

fn command(id: &str, name: &str) -> Value {
    let input = json!({"CommandLine": name});
    json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": name, "kind": "execute", "status": "in_progress", "rawInput": input})
}

fn command_ended(id: &str) -> Value {
    json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": "completed", "rawOutput": {"exit_code": 0}})
}

fn usage() -> Value {
    json!({"sessionUpdate": "usage_update", "used": 100, "size": 1000})
}

fn echo(prompt: &Value) -> Value {
    json!({"sessionUpdate": "user_message_chunk", "content": prompt["params"]["prompt"][0]})
}

fn done() -> Value {
    json!({"result": {"stopReason": "end_turn"}})
}

fn asks_for_result(prompt: &Value) -> bool {
    prompt["params"]["prompt"][0]["text"].as_str().unwrap_or_default().starts_with(NOTE)
}

/// One line for each thing that the app hears of the chat.
fn line(event: FacadeEvent) -> Option<String> {
    let FacadeEvent::Notification(note) = event else { return Some(format!("{event:?}")) };
    let params = &note.params;
    match note.method.as_str() {
        "turn/started" => Some(if params["unprompted"] == true { "a turn starts by itself" } else { "a turn starts" }.into()),
        "turn/completed" => Some(format!("the turn ends: {}", params["turn"]["status"].as_str().unwrap())),
        "codebot/background-work" => Some(if params["running"] == true { "the chat waits" } else { "the chat does not wait" }.into()),
        "item/completed" if params["item"]["type"] == "toolCall" => {
            Some(format!("{}: {}", params["item"]["name"].as_str().unwrap(), params["item"]["status"].as_str().unwrap()))
        }
        "item/completed" => Some(params["item"]["text"].as_str().unwrap().to_string()),
        _ => None,
    }
}

/// What the app hears until a turn ended `turns` times.
async fn hears(world: &mut World, turns: usize) -> Vec<String> {
    let mut heard = Vec::new();
    let mut ended = 0;
    while ended < turns {
        let event = tokio::time::timeout(40 * MINUTE, world.events.recv()).await;
        let Ok(Some(event)) = event else { panic!("no more after {heard:?}") };
        let Some(line) = line(event) else { continue };
        ended += usize::from(line.starts_with("the turn ends"));
        heard.push(line);
    }
    heard
}

/// What the app hears in the next `time`.
async fn hears_for(world: &mut World, time: Duration) -> Vec<String> {
    let until = Instant::now() + time;
    let mut heard = Vec::new();
    while let Ok(event) = tokio::time::timeout_at(until, world.events.recv()).await {
        let Some(event) = event else { break };
        heard.extend(line(event));
    }
    heard
}

/// The agent moves a command to the background and answers.
async fn leaves_command(world: &mut World, own_chat: bool) {
    world.thread().await;
    start(world, own_chat).await;
    world.update(command("build", "npm run build"));
    world.update(text("The build runs."));
    world.end_prompt("s1", done()).await;
}

const FIRST_TURN: [&str; 4] = ["a turn starts", "The build runs.", "the chat waits", "the turn ends: completed"];

#[tokio::test(start_paused = true)]
async fn a_reply_that_comes_by_itself_after_a_command_shows_in_a_new_turn() {
    let mut world = gemini(changed_at(1));
    leaves_command(&mut world, true).await;
    assert_eq!(hears(&mut world, 1).await, FIRST_TURN);
    assert!(world.facade.wakes_after_background_work("s1"));
    assert_eq!(hears_for(&mut world, 10 * SECOND).await, [""; 0]);
    world.update(command_ended("build"));
    world.update(text("The build finished: 42 files."));
    world.update(usage());
    let replied = Instant::now();
    let lines = ["the chat does not wait", "a turn starts by itself", "npm run build: completed", "The build finished: 42 files.", "the turn ends: completed"];
    assert_eq!(hears(&mut world, 1).await, lines);
    assert!(replied.elapsed() < 10 * SECOND, "{:?}", replied.elapsed());
    assert!(!world.facade.wakes_after_background_work("s1"));
    assert_eq!(hears_for(&mut world, 35 * MINUTE).await, [""; 0]);
    assert_eq!(world.heard_all("session/prompt").len(), 1, "it must not be asked for a result that it gave");
}

#[tokio::test(start_paused = true)]
async fn a_silent_cli_is_asked_for_the_result_of_its_command() {
    let mut world = gemini(json!([changed_at(1), changed_at(1), changed_at(2)]));
    leaves_command(&mut world, true).await;
    assert_eq!(hears(&mut world, 1).await, FIRST_TURN);
    let ended = Instant::now();
    assert_eq!(hears_for(&mut world, 30 * SECOND).await, [""; 0]);
    let asks = ["the chat does not wait", "a turn starts by itself"];
    assert_eq!(hears_for(&mut world, 10 * SECOND).await, asks, "{:?}", ended.elapsed());
    let prompt = world.prompt(1).await;
    assert!(asks_for_result(&prompt), "{prompt}");
    world.update(echo(&prompt));
    world.update(command_ended("build"));
    world.update(text("The build finished."));
    world.answer(&prompt, done());
    assert_eq!(hears(&mut world, 1).await, ["npm run build: completed", "The build finished.", "the turn ends: completed"]);
    assert_eq!(hears_for(&mut world, 35 * MINUTE).await, [""; 0]);
    assert_eq!(world.heard_all("session/prompt").len(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_run_of_a_routine_waits_for_its_command() {
    let mut world = gemini(changed_at(1));
    leaves_command(&mut world, false).await;
    assert_eq!(hears_for(&mut world, 12 * MINUTE).await, ["a turn starts"]);
    world.update(command_ended("build"));
    world.update(text("The build finished."));
    world.update(usage());
    let lines = ["npm run build: completed", "The build runs.\nThe build finished.", "the turn ends: completed"];
    assert_eq!(hears(&mut world, 1).await, lines);
    assert_eq!(hears_for(&mut world, 35 * MINUTE).await, [""; 0]);
    assert_eq!(world.heard_all("session/prompt").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_run_of_a_routine_asks_a_silent_cli_for_the_result() {
    let mut world = gemini(json!([changed_at(1), changed_at(2)]));
    leaves_command(&mut world, false).await;
    let prompt = async {
        tokio::time::sleep(33 * SECOND).await;
        world.prompt(1).await
    }
    .await;
    assert!(asks_for_result(&prompt), "{prompt}");
    world.update(command_ended("build"));
    world.update(text("The build finished."));
    world.answer(&prompt, done());
    let lines = ["a turn starts", "npm run build: completed", "The build runs.\nThe build finished.", "the turn ends: completed"];
    assert_eq!(hears(&mut world, 1).await, lines);
}

#[tokio::test(start_paused = true)]
async fn a_message_that_sees_the_end_of_the_command_ends_the_wait() {
    let mut world = gemini(changed_at(1));
    leaves_command(&mut world, true).await;
    hears(&mut world, 1).await;
    start(&world, true).await;
    let prompt = world.prompt(1).await;
    world.update(command_ended("build"));
    world.update(text("It is done."));
    world.answer(&prompt, done());
    let lines = ["the chat does not wait", "a turn starts", "npm run build: completed", "It is done.", "the turn ends: completed"];
    assert_eq!(hears(&mut world, 1).await, lines);
    assert!(!world.facade.wakes_after_background_work("s1"));
    assert_eq!(hears_for(&mut world, 35 * MINUTE).await, [""; 0]);
}

#[tokio::test(start_paused = true)]
async fn a_message_while_the_command_runs_does_not_end_the_wait() {
    let mut world = gemini(changed_at(1));
    leaves_command(&mut world, true).await;
    hears(&mut world, 1).await;
    start(&world, true).await;
    let prompt = world.prompt(1).await;
    world.update(text("It still runs."));
    world.answer(&prompt, done());
    let lines = ["the chat does not wait", "a turn starts", "It still runs.", "the chat waits", "the turn ends: completed"];
    assert_eq!(hears(&mut world, 1).await, lines);
    world.update(command_ended("build"));
    world.update(text("The build finished."));
    world.update(usage());
    let lines = ["the chat does not wait", "a turn starts by itself", "npm run build: completed", "The build finished.", "the turn ends: completed"];
    assert_eq!(hears(&mut world, 1).await, lines);
}

#[tokio::test(start_paused = true)]
async fn the_result_of_a_subagent_shows_one_time() {
    let mut world = gemini(json!([changed_at(1), changed_at(1), changed_at(2)]));
    world.thread().await;
    start(&world, true).await;
    world.update(json!({"sessionUpdate": "tool_call", "toolCallId": "sub", "title": "invoke_subagent", "kind": "other", "status": "completed"}));
    world.update(text("A subagent looks."));
    world.end_prompt("s1", done()).await;
    let lines = ["a turn starts", "invoke_subagent: completed", "A subagent looks.", "the turn ends: completed"];
    assert_eq!(hears(&mut world, 1).await, lines);
    assert_eq!(hears_for(&mut world, 7 * SECOND).await, ["a turn starts by itself"]);
    let prompt = world.prompt(1).await;
    assert!(asks_for_result(&prompt), "{prompt}");
    world.update(text("The subagent found 3 files."));
    world.update(echo(&prompt));
    world.update(text("It found 3 files."));
    world.answer(&prompt, done());
    assert_eq!(hears(&mut world, 1).await, ["It found 3 files.", "the turn ends: completed"]);
    assert_eq!(hears_for(&mut world, 35 * MINUTE).await, [""; 0]);
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_does_not_repeat_the_prompt_keeps_its_answer() {
    let mut world = gemini(json!([changed_at(1), changed_at(2)]));
    leaves_command(&mut world, true).await;
    hears(&mut world, 1).await;
    tokio::time::sleep(34 * SECOND).await;
    let prompt = world.prompt(1).await;
    world.update(text("The build finished."));
    world.answer(&prompt, done());
    let lines = ["the chat does not wait", "a turn starts by itself", "The build finished.", "the turn ends: completed"];
    assert_eq!(hears(&mut world, 1).await, lines);
}

#[tokio::test(start_paused = true)]
async fn a_reply_can_start_the_next_command() {
    let mut world = gemini(changed_at(1));
    leaves_command(&mut world, true).await;
    hears(&mut world, 1).await;
    world.update(command_ended("build"));
    world.update(text("The build finished."));
    world.update(command("test", "npm test"));
    world.update(usage());
    let lines = ["the chat does not wait", "a turn starts by itself", "npm run build: completed", "The build finished.", "the chat waits", "the turn ends: completed"];
    assert_eq!(hears(&mut world, 1).await, lines);
    world.update(command_ended("test"));
    world.update(text("The tests passed."));
    world.update(usage());
    let lines = ["the chat does not wait", "a turn starts by itself", "npm test: completed", "The tests passed.", "the turn ends: completed"];
    assert_eq!(hears(&mut world, 1).await, lines);
    assert_eq!(world.heard_all("session/prompt").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_message_during_a_reply_joins_it() {
    let mut world = gemini(changed_at(1));
    leaves_command(&mut world, true).await;
    hears(&mut world, 1).await;
    world.update(command_ended("build"));
    world.update(text("The build finished."));
    let turn = world.told("turn/started").await["turn"]["id"].as_str().unwrap().to_string();
    let refused = world.facade.turn_start("s1", "And now?").await;
    assert!(matches!(refused, Err(ClientError::TurnActive(_))), "{refused:?}");
    world.facade.turn_steer("s1", &turn, None, json!([{"type": "text", "text": "And now?"}])).await.unwrap();
    let prompt = world.prompt(1).await;
    world.update(text("Now the tests."));
    world.answer(&prompt, done());
    let heard = hears(&mut world, 1).await;
    assert_eq!(heard.last().unwrap(), "the turn ends: completed", "{heard:?}");
    assert!(heard.iter().any(|line| line.contains("Now the tests.")), "{heard:?}");
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_wait() {
    let mut world = gemini(json!([changed_at(1), changed_at(1), changed_at(1), changed_at(2)]));
    world.thread().await;
    let turn = start(&world, false).await;
    world.update(command("build", "npm run build"));
    world.end_prompt("s1", done()).await;
    assert_eq!(hears_for(&mut world, 3 * SECOND).await, ["a turn starts"]);
    world.facade.turn_interrupt("s1", Some(&turn)).unwrap();
    assert_eq!(hears(&mut world, 1).await, ["npm run build: interrupted", "the turn ends: interrupted"]);
    assert_eq!(hears_for(&mut world, 35 * MINUTE).await, [""; 0]);
    assert_eq!(world.heard_all("session/prompt").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_wait_ends_with_the_agent() {
    for own_chat in [true, false] {
        let mut world = gemini(changed_at(1));
        leaves_command(&mut world, own_chat).await;
        let mut heard = hears_for(&mut world, 5 * SECOND).await;
        world.say = mpsc::unbounded_channel().0;
        heard.extend(hears_for(&mut world, 35 * MINUTE).await);
        let after = heard.split_off(if own_chat { FIRST_TURN.len() } else { 1 });
        if own_chat {
            assert_eq!(after[0], "the chat does not wait", "{after:?}");
            assert_eq!(after.len(), 2, "{after:?}");
        } else {
            assert_eq!(after.last().unwrap(), "the turn ends: failed", "{after:?}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_chat_with_a_running_command_stays_open() {
    let mut world = gemini(changed_at(1));
    leaves_command(&mut world, true).await;
    hears(&mut world, 1).await;
    let closed = |world: &World| world.heard_all("session/close").iter().filter(|close| close["params"]["sessionId"] == "s1").count();
    tokio::time::sleep(25 * MINUTE).await;
    assert_eq!((world.facade.runs_background_work(), closed(&world)), (true, 0));
    tokio::time::sleep(12 * MINUTE).await;
    assert_eq!((world.facade.runs_background_work(), closed(&world)), (false, 1));
    assert_eq!(hears_for(&mut world, SECOND).await, ["the chat does not wait"]);
}
