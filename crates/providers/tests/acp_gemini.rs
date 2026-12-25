//! Gemini (the Antigravity CLI) on the facade: the failures that it sends as answers, its sign-in and usage limits, a
//! stop, messages into a running turn, lost messages and silent turns, and MCP servers that stop every turn.
#[path = "support/acp_world.rs"]
mod acp_world;

use acp_world::{World, answers, text, world_with};
use codebot_providers::acp_facade::{FacadeEvent, FacadeOptions, MCP_SERVER_FAILED_METHOD, OpenParams, ToolLists};
use codebot_providers::acp_flavor::Flavor;
use codebot_providers::acp_gemini::GeminiOptions;
use codebot_providers::antigravity_usage::AntigravityAccount;
use codebot_providers::codex::ClientError;
use codebot_providers::kimi::HttpReply;
use codebot_providers::usage_http::UsagePost;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::Instant;

const MINUTE: Duration = Duration::from_secs(60);
const PAGE: &str = "https://accounts.google.com/signin/continue?x=1";

/// Google's server: the answer of each call.
struct Google(Value);

impl UsagePost for Google {
    fn post(&self, url: &str, bearer: &str, _: &str, _: &Value, _: Duration) -> Result<HttpReply, String> {
        assert_eq!(bearer, "token");
        let call = url.rsplit(':').next().unwrap();
        Ok(HttpReply { status: 200, body: Ok(self.0[call].to_string().into_bytes()) })
    }
}

fn options(folder: &Path, google: Option<Value>) -> FacadeOptions {
    let token_file = folder.join("token");
    std::fs::write(&token_file, json!({"token": {"access_token": "token", "expiry": "2999-01-01T00:00:00Z"}}).to_string()).unwrap();
    let gemini = GeminiOptions {
        app_data: folder.to_path_buf(),
        uses_key: false,
        account: google.map(|answers| AntigravityAccount { token_file, http: Arc::new(Google(answers)) }),
        settings_unreadable: "Gemini cannot open its settings.".into(),
    };
    let (provider, label) = ("antigravity".to_string(), "Gemini".to_string());
    FacadeOptions { provider, label, gemini: Some(gemini), sign_in_message: "Sign in to Gemini.".into(), ..FacadeOptions::default() }
}

fn version(version: &str) -> Value {
    let capabilities = json!({"loadSession": true, "sessionCapabilities": {"resume": {}, "close": {}, "list": {}}});
    json!({"initialize": {"result": {"protocolVersion": 1, "agentCapabilities": capabilities, "agentInfo": {"name": "agy", "version": version}}}})
}

fn thought(text: &str) -> Value {
    json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": text}})
}

fn done() -> Value {
    json!({"result": {"stopReason": "end_turn"}})
}

/// What the app hears of a turn until it ends.
#[derive(Debug, Default)]
struct Turn {
    status: String,
    streamed: String,
    answers: Vec<String>,
    notes: Vec<String>,
    error: Value,
    failed_server: Value,
}

async fn turn_of(world: &mut World) -> Turn {
    let mut turn = Turn::default();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    while turn.status.is_empty() {
        let event = tokio::time::timeout(30 * MINUTE, world.events.recv()).await.expect("the turn never ended").expect("closed");
        let FacadeEvent::Notification(note) = event else { continue };
        let params = &note.params;
        match note.method.as_str() {
            "item/agentMessage/delta" => turn.streamed += &text(&params["delta"]),
            "item/completed" if params["item"]["phase"] == "final_answer" => turn.answers.push(text(&params["item"]["text"])),
            "codebot/turn-progress" => turn.notes.push(text(&params["detail"])),
            "error" => turn.error = params.clone(),
            MCP_SERVER_FAILED_METHOD => turn.failed_server = params.clone(),
            "turn/completed" => turn.status = text(&params["turn"]["status"]),
            _ => {}
        }
    }
    if let Ok(Some(FacadeEvent::Notification(note))) = tokio::time::timeout(Duration::from_millis(50), world.events.recv()).await
        && note.method == MCP_SERVER_FAILED_METHOD
    {
        turn.failed_server = note.params;
    }
    turn
}

/// A turn in which the agent sends `updates` and then ends the message normally.
async fn answered(options: FacadeOptions, updates: &[Value]) -> Turn {
    let mut world = world_with(Flavor::Antigravity, options, answers(json!({})));
    let thread = world.thread().await;
    world.turn(&thread).await;
    for update in updates {
        world.update(update.clone());
    }
    world.end_prompt("s1", done()).await;
    turn_of(&mut world).await
}

#[tokio::test(start_paused = true)]
async fn a_used_up_limit_that_comes_as_an_answer_fails_the_turn() {
    let folder = tempfile::tempdir().unwrap();
    let limit = text("⚠ Usage Limit Reached\n\nYour limit resets at 18:00.");
    let turn = answered(options(folder.path(), None), &[limit]).await;
    assert_eq!((turn.status.as_str(), turn.streamed.as_str()), ("failed", ""), "{turn:?}");
    assert_eq!(turn.error["causeCode"], "usage_limit");
    assert!(turn.error["message"].as_str().unwrap().contains("Your limit resets at 18:00."), "{turn:?}");
    assert!(turn.answers.is_empty(), "{turn:?}");
}

#[tokio::test(start_paused = true)]
async fn a_failure_after_an_answer_keeps_the_answer() {
    let folder = tempfile::tempdir().unwrap();
    let failure = text("\n⚠ Error 503, Message: The service is overloaded., Status: UNAVAILABLE");
    let turn = answered(options(folder.path(), None), &[text("Part one."), failure]).await;
    assert_eq!((turn.status.as_str(), turn.streamed.as_str()), ("failed", "Part one."), "{turn:?}");
    assert_eq!((turn.answers, turn.error["causeCode"].clone()), (vec!["Part one.".to_string()], json!("provider_unavailable")));
}

#[tokio::test(start_paused = true)]
async fn the_notes_of_a_new_try_are_no_part_of_the_answer() {
    let folder = tempfile::tempdir().unwrap();
    let retry = text("\n⚠ API error (attempt 1): Error 503, Message: Busy., Status: UNAVAILABLE");
    let turn = answered(options(folder.path(), None), &[retry.clone(), text("Hello")]).await;
    assert_eq!((turn.status.as_str(), turn.streamed.as_str()), ("completed", "Hello"), "{turn:?}");
    assert_eq!(turn.notes.len(), 2, "{turn:?}");
    let turn = answered(options(folder.path(), None), &[retry]).await;
    assert_eq!((turn.status.as_str(), turn.error["causeCode"].clone()), ("failed", json!("provider_unavailable")), "{turn:?}");
}

#[tokio::test(start_paused = true)]
async fn a_thought_inside_an_answer_does_not_split_it() {
    let folder = tempfile::tempdir().unwrap();
    let turn = answered(options(folder.path(), None), &[text("One."), thought("hm"), text("Two.")]).await;
    assert_eq!((turn.status.as_str(), turn.answers), ("completed", vec!["One.\nTwo.".to_string()]));
}

#[tokio::test(start_paused = true)]
async fn a_tool_call_as_text_is_no_answer() {
    let folder = tempfile::tempdir().unwrap();
    let call = [text("call:default_api:"), text("read_file{path:\"a\"}")];
    let turn = answered(options(folder.path(), None), &call).await;
    assert_eq!((turn.status.as_str(), turn.streamed.as_str()), ("failed", ""), "{turn:?}");
    assert_eq!(turn.error["causeCode"], "empty_answer");
    let turn = answered(options(folder.path(), None), &[text("call"), text(" me later")]).await;
    assert_eq!((turn.status.as_str(), turn.streamed.as_str()), ("completed", "call me later"), "{turn:?}");
}

#[tokio::test(start_paused = true)]
async fn the_page_of_the_account_check_comes_from_google() {
    let folder = tempfile::tempdir().unwrap();
    let google = json!({"loadCodeAssist": {"ineligibleTiers": [{"reasonCode": "VALIDATION_REQUIRED", "validationUrl": PAGE}]}});
    let stopped = text("\n⚠ Agent execution terminated due to error.");
    let turn = answered(options(folder.path(), Some(google)), &[stopped.clone()]).await;
    assert_eq!((turn.error["link"].clone(), turn.error["causeCode"].clone()), (json!(PAGE), json!("authentication")), "{turn:?}");
    assert!(turn.error["message"].as_str().unwrap().starts_with("Google must verify your account"), "{turn:?}");
    let turn = answered(options(folder.path(), Some(json!({"loadCodeAssist": {}}))), &[stopped]).await;
    assert!(turn.error["message"].as_str().unwrap().starts_with("Gemini stopped because of an error."), "{turn:?}");
    assert_eq!(turn.error.get("link"), None);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_did_not_start_is_told_to_the_app() {
    let folder = tempfile::tempdir().unwrap();
    let failure = text("⚠ The MCP server 'mail' failed to initialize: spawn ENOENT. Fix the MCP server or remove it.");
    let turn = answered(options(folder.path(), None), &[failure]).await;
    assert_eq!(turn.status, "failed");
    assert_eq!(turn.failed_server, json!({"threadId": "s1", "name": "mail", "reason": "spawn ENOENT"}));
}

#[tokio::test(start_paused = true)]
async fn a_refused_sign_in_names_its_reason() {
    let refused = json!({"session/new": {"error": {"code": -32000, "message": "Authentication required"}}});
    let folder = tempfile::tempdir().unwrap();
    let start = async |options: FacadeOptions| {
        let world = world_with(Flavor::Antigravity, options, answers(refused.clone()));
        let started = world.facade.initialize().await;
        assert!(!world.heard_all("session/new").is_empty());
        (started, world.facade.is_signed_in())
    };
    let signed_out = start(options(folder.path(), None)).await;
    assert!(matches!(signed_out, (Ok(()), false)), "{signed_out:?}");
    let key = FacadeOptions { key_refused_message: Some("The key is refused.".into()), ..options(folder.path(), None) };
    assert!(matches!(start(key).await, (Err(ClientError::SignIn(text)), false) if text == "The key is refused."));
    std::fs::create_dir(folder.path().join("settings.json")).unwrap();
    let (blocked, _) = start(options(folder.path(), None)).await;
    assert_eq!(blocked.unwrap_err().to_string(), "Gemini cannot open its settings.");
}

#[tokio::test(start_paused = true)]
async fn the_usage_limits_come_from_the_account_of_the_cli() {
    let folder = tempfile::tempdir().unwrap();
    let bucket = |left: f64| json!({"window": "WEEKLY", "remainingFraction": left, "resetTime": "2999-01-01T00:00:00Z"});
    let groups = json!([
        {"displayName": "Gemini Models", "description": "Models within this group: Gemini 3 Pro", "buckets": [bucket(0.25)]},
        {"displayName": "Other Models", "description": "Models within this group: Claude Sonnet", "buckets": [bucket(0.5)]},
    ]);
    let google = json!({"loadCodeAssist": {"cloudaicompanionProject": "p"}, "retrieveUserQuotaSummary": {"groups": groups}});
    let world = world_with(Flavor::Antigravity, options(folder.path(), Some(google)), answers(json!({})));
    for (model, used) in [("gemini-3-pro", 75.0), ("claude-sonnet", 50.0)] {
        let limits = world.facade.request("account/rateLimits/read", &json!({"model": model})).await.unwrap();
        assert_eq!(limits["rateLimits"]["secondary"]["usedPercent"].as_f64(), Some(used), "{limits}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_turn_at_once_and_the_next_message_opens_the_chat_again() {
    let folder = tempfile::tempdir().unwrap();
    let mut world = world_with(Flavor::Antigravity, options(folder.path(), None), answers(json!({"session/resume": {"result": {}}})));
    let thread = world.thread().await;
    world.turn(&thread).await;
    world.prompt(0).await;
    let stopped = Instant::now();
    world.facade.request("turn/interrupt", &json!({"threadId": thread})).await.unwrap();
    assert_eq!(turn_of(&mut world).await.status, "interrupted");
    assert!(stopped.elapsed() < Duration::from_secs(1), "{:?}", stopped.elapsed());
    world.hears("the stop", |message| message["method"] == "session/cancel").await;
    assert!(world.heard_all("session/resume").is_empty());
    world.turn(&thread).await;
    let second = world.prompt(1).await;
    assert_eq!(world.heard_all("session/resume").len(), 1);
    world.answer(&second, json!({"result": {"stopReason": "end_turn"}}));
}

#[tokio::test(start_paused = true)]
async fn a_message_goes_into_the_running_turn_of_a_new_cli() {
    let folder = tempfile::tempdir().unwrap();
    let steer = |turn: &str| json!({"threadId": "s1", "expectedTurnId": turn, "input": [{"type": "text", "text": "And?"}]});
    let mut world = world_with(Flavor::Antigravity, options(folder.path(), None), answers(version("1.5.0")));
    let thread = world.thread().await;
    let turn = world.turn(&thread).await;
    let first = world.prompt(0).await;
    world.update(text("One. "));
    world.facade.request("turn/steer", &steer(&turn)).await.unwrap();
    let second = world.prompt(1).await;
    world.answer(&first, done());
    world.update(text("Two."));
    world.answer(&second, done());
    let ended = turn_of(&mut world).await;
    assert_eq!((ended.status.as_str(), ended.streamed.as_str()), ("completed", "One. Two."), "{ended:?}");

    let old = world_with(Flavor::Antigravity, options(folder.path(), None), answers(version("1.4.9")));
    let thread = old.thread().await;
    let turn = old.turn(&thread).await;
    old.prompt(0).await;
    old.update(text("One."));
    assert!(old.facade.request("turn/steer", &steer(&turn)).await.is_err());
    assert_eq!(old.heard_all("session/prompt").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_message_that_the_cli_refuses_does_not_end_the_running_turn() {
    let folder = tempfile::tempdir().unwrap();
    let mut world = world_with(Flavor::Antigravity, options(folder.path(), None), answers(version("1.6.1")));
    let thread = world.thread().await;
    let turn = world.turn(&thread).await;
    let first = world.prompt(0).await;
    world.update(text("One."));
    let steer = json!({"threadId": thread, "expectedTurnId": turn, "input": [{"type": "text", "text": "And?"}]});
    let refuse = async {
        let second = world.prompt(1).await;
        world.answer(&second, json!({"error": {"code": -32603, "message": "A prompt is running."}}));
    };
    let (sent, ()) = tokio::join!(world.facade.request("turn/steer", &steer), refuse);
    assert!(sent.is_err());
    world.answer(&first, done());
    let ended = turn_of(&mut world).await;
    assert_eq!((ended.status.as_str(), ended.streamed.as_str()), ("completed", "One."), "{ended:?}");
}

#[tokio::test(start_paused = true)]
async fn a_silent_turn_ends_only_when_no_work_takes_so_long() {
    let folder = tempfile::tempdir().unwrap();
    let mut world = world_with(Flavor::Antigravity, options(folder.path(), None), answers(json!({"session/list": {"result": {"sessions": []}}})));
    let thread = world.thread().await;
    world.turn(&thread).await;
    world.prompt(0).await;
    world.update(thought("hm"));
    let started = Instant::now();
    let ended = turn_of(&mut world).await;
    assert_eq!((ended.status.as_str(), ended.error["causeCode"].clone()), ("failed", json!("stalled")), "{ended:?}");
    assert!((15 * MINUTE..21 * MINUTE).contains(&started.elapsed()), "{:?}", started.elapsed());
    assert!(world.heard_all("session/list").len() >= 2);
}

#[tokio::test(start_paused = true)]
async fn the_log_names_the_cause_of_a_silent_turn() {
    let folder = tempfile::tempdir().unwrap();
    let mut world = world_with(Flavor::Antigravity, options(folder.path(), None), answers(json!({"session/list": {"result": {"sessions": []}}})));
    let thread = world.thread().await;
    world.turn(&thread).await;
    world.prompt(0).await;
    world.update(thought("hm"));
    std::fs::create_dir(folder.path().join("log")).unwrap();
    let line = "Sending user message to conversation s1\nagent executor error: Error 429, Message: Too many requests, Status: RESOURCE_EXHAUSTED";
    std::fs::write(folder.path().join("log/a.log"), line).unwrap();
    let later = std::time::SystemTime::now() + Duration::from_secs(2);
    std::fs::File::options().write(true).open(folder.path().join("log/a.log")).unwrap().set_modified(later).unwrap();
    let ended = turn_of(&mut world).await;
    assert_eq!((ended.status.as_str(), ended.error["causeCode"].clone()), ("failed", json!("rate_limit")), "{ended:?}");
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_does_not_answer_any_more_is_ended() {
    let folder = tempfile::tempdir().unwrap();
    let mut world = world_with(Flavor::Antigravity, options(folder.path(), None), answers(json!({})));
    let thread = world.thread().await;
    world.turn(&thread).await;
    world.prompt(0).await;
    let ended = tokio::time::timeout(10 * MINUTE, async {
        loop {
            if let Some(FacadeEvent::Exit { message, .. }) = world.events.recv().await {
                return message;
            }
        }
    });
    assert_eq!(ended.await.expect("the agent was not ended"), "Gemini did not answer in time, so CodeBot ended its process.");
}

fn session_again() -> Value {
    answers(json!({"session/resume": {"result": {}}, "session/list": {"result": {"sessions": []}}}))
}

#[tokio::test(start_paused = true)]
async fn a_lost_message_goes_out_one_more_time() {
    let folder = tempfile::tempdir().unwrap();
    let mut world = world_with(Flavor::Antigravity, options(folder.path(), None), session_again());
    let thread = world.thread().await;
    world.turn(&thread).await;
    let first = world.prompt(0).await;
    tokio::time::sleep(3 * MINUTE - Duration::from_secs(1)).await;
    assert!(world.heard_all("session/cancel").is_empty());
    tokio::time::sleep(Duration::from_secs(2)).await;
    let second = world.prompt(1).await;
    assert_eq!((world.heard_all("session/cancel").len(), world.heard_all("session/resume").len()), (1, 1));
    assert_eq!(second["params"], first["params"]);
    world.answer(&first, json!({"result": {"stopReason": "cancelled"}}));
    world.update(text("Here I am."));
    world.answer(&second, done());
    let turn = turn_of(&mut world).await;
    assert_eq!((turn.status.as_str(), turn.answers), ("completed", vec!["Here I am.".to_string()]));

    world.turn(&thread).await;
    world.prompt(2).await;
    let started = Instant::now();
    let turn = turn_of(&mut world).await;
    assert_eq!((turn.status.as_str(), turn.error["causeCode"].clone()), ("failed", json!("stalled")), "{turn:?}");
    assert!((6 * MINUTE..7 * MINUTE).contains(&started.elapsed()), "{:?}", started.elapsed());
    assert_eq!(world.heard_all("session/prompt").len(), 4);
    world.turn(&thread).await;
    let next = world.prompt(4).await;
    assert_eq!(world.heard_all("session/resume").len(), 3, "the next message opens the chat again");
    world.answer(&next, done());
}

#[tokio::test(start_paused = true)]
async fn a_stop_while_a_lost_message_goes_out_again_ends_the_turn() {
    let folder = tempfile::tempdir().unwrap();
    let mut world = world_with(Flavor::Antigravity, options(folder.path(), None), answers(json!({})));
    let thread = world.thread().await;
    world.turn(&thread).await;
    world.prompt(0).await;
    tokio::time::sleep(3 * MINUTE + Duration::from_secs(1)).await;
    let resume = world.hears("the chat to open", |message| message["method"] == "session/resume").await;
    world.facade.request("turn/interrupt", &json!({"threadId": thread})).await.unwrap();
    world.answer(&resume, json!({"result": {}}));
    assert_eq!(turn_of(&mut world).await.status, "interrupted");
    tokio::time::sleep(4 * MINUTE).await;
    assert_eq!(world.heard_all("session/prompt").len(), 1);
}

const MAIL_FAILED: &str = "⚠ The MCP server 'mail' failed to initialize: spawn ENOENT. Fix the MCP server or remove it.";
const TOOL_REFUSED: &str = "\n⚠ agent executor error: building toolbox: tool \"mcp_mail_get-contact\" advertises an invalid parameter schema: type";

/// A chat with these MCP servers of the user.
async fn chat_with(world: &World, servers: &[&str]) -> String {
    let given = servers.iter().map(|name| json!({"name": name, "command": "x", "args": [], "env": []})).collect();
    world.facade.initialize().await.unwrap();
    world.facade.thread_start_with(&OpenParams { cwd: "/w".into(), mcp_servers: Some(given), ..OpenParams::default() }).await.unwrap()
}

fn servers_of(request: &Value) -> Vec<&str> {
    request["params"]["mcpServers"].as_array().unwrap().iter().filter_map(|server| server["name"].as_str()).collect()
}

#[tokio::test(start_paused = true)]
async fn a_turn_runs_again_without_the_server_that_stopped_it() {
    let reports = [
        (MAIL_FAILED, json!({"threadId": "s1", "name": "mail", "reason": "spawn ENOENT"})),
        (TOOL_REFUSED, json!({"threadId": "s1", "name": "mail", "tool": "get-contact"})),
    ];
    for (failure, report) in reports {
        let folder = tempfile::tempdir().unwrap();
        let mut world = world_with(Flavor::Antigravity, options(folder.path(), None), session_again());
        let thread = chat_with(&world, &["mail", "notes"]).await;
        world.turn(&thread).await;
        let first = world.prompt(0).await;
        world.update(text(failure));
        world.answer(&first, done());
        let second = world.prompt(1).await;
        assert_eq!(second["params"], first["params"]);
        let opened = world.heard_all("session/resume");
        assert_eq!((opened.len(), servers_of(&opened[0])), (1, vec!["notes"]));
        world.update(text("Done."));
        world.answer(&second, done());
        let turn = turn_of(&mut world).await;
        assert_eq!((turn.status.as_str(), turn.streamed.as_str()), ("completed", "Done."), "{turn:?}");
        assert_eq!((turn.answers.clone(), turn.failed_server.clone()), (vec!["Done.".to_string()], report), "{turn:?}");

        world.turn(&thread).await;
        let third = world.prompt(2).await;
        assert_eq!(world.heard_all("session/resume").len(), 1, "the chat stays open without the server");
        world.answer(&third, done());
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_that_the_app_did_not_give_stays() {
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().join("antigravity-acp");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(home.path().join("config")).unwrap();
    let own = json!({"mcpServers": {"mail_get-contact": {"command": "x"}}});
    std::fs::write(home.path().join("config/mcp_config.json"), own.to_string()).unwrap();
    let refused = TOOL_REFUSED.replace("get-contact", "get-contact_all");
    for (given, failure) in [(vec!["notes"], MAIL_FAILED.to_string()), (vec!["mail", "notes"], refused)] {
        let mut world = world_with(Flavor::Antigravity, options(&folder, None), session_again());
        let thread = chat_with(&world, &given).await;
        world.turn(&thread).await;
        let first = world.prompt(0).await;
        world.update(text(&failure));
        world.answer(&first, done());
        let turn = turn_of(&mut world).await;
        assert_eq!(turn.status, "failed", "{turn:?}");
        assert_eq!((world.heard_all("session/prompt").len(), world.heard_all("session/resume").len()), (1, 0));
    }
}

#[tokio::test(start_paused = true)]
async fn a_failure_after_some_work_does_not_do_the_work_again() {
    let folder = tempfile::tempdir().unwrap();
    let mut world = world_with(Flavor::Antigravity, options(folder.path(), None), session_again());
    let thread = chat_with(&world, &["mail"]).await;
    world.turn(&thread).await;
    let first = world.prompt(0).await;
    world.update(json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "ls", "kind": "execute", "status": "completed"}));
    world.update(text(TOOL_REFUSED));
    world.answer(&first, done());
    let turn = turn_of(&mut world).await;
    assert_eq!(turn.status, "failed", "{turn:?}");
    assert_eq!(world.heard_all("session/prompt").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stop_while_the_chat_opens_without_a_server_sends_nothing_more() {
    let folder = tempfile::tempdir().unwrap();
    let mut world = world_with(Flavor::Antigravity, options(folder.path(), None), answers(json!({})));
    let thread = chat_with(&world, &["mail"]).await;
    world.turn(&thread).await;
    let first = world.prompt(0).await;
    world.update(text(MAIL_FAILED));
    world.answer(&first, done());
    let resume = world.hears("the chat to open", |message| message["method"] == "session/resume").await;
    world.facade.request("turn/interrupt", &json!({"threadId": thread})).await.unwrap();
    world.answer(&resume, json!({"result": {}}));
    let turn = turn_of(&mut world).await;
    assert_eq!((turn.status.as_str(), turn.answers.len()), ("interrupted", 0), "{turn:?}");
    tokio::time::sleep(MINUTE).await;
    assert_eq!(world.heard_all("session/prompt").len(), 1);
}

/// A chat of this CLI release that has the tools of CodeBot. The flag says whether the agent reads them in time.
async fn chat_with_tools(folder: &Path, release: &str) -> (World, String, Arc<AtomicBool>) {
    let in_time = Arc::new(AtomicBool::new(false));
    let read = in_time.clone();
    let lists = ToolLists(Arc::new(move |thread, from, limit| {
        assert!(thread == "s1" && from > 0 && limit >= 6_000, "{thread} {from} {limit}");
        read.load(Ordering::SeqCst)
    }));
    let mut agent = version(release);
    agent["session/resume"] = json!({"result": {}});
    let world = world_with(Flavor::Antigravity, FacadeOptions { tool_lists: Some(lists), ..options(folder, None) }, answers(agent));
    let bridge_servers = vec![json!({"type": "http", "name": "codebot", "url": "http://127.0.0.1:1/mcp", "headers": []})];
    world.facade.initialize().await.unwrap();
    let thread = world.facade.thread_start_with(&OpenParams { cwd: "/w".into(), bridge_servers, ..OpenParams::default() }).await.unwrap();
    (world, thread, in_time)
}

#[tokio::test(start_paused = true)]
async fn a_turn_without_the_tools_of_codebot_fails_and_the_next_message_opens_the_chat_again() {
    let folder = tempfile::tempdir().unwrap();
    let (mut world, thread, in_time) = chat_with_tools(folder.path(), "1.5.12").await;
    for (number, (state, opened)) in [("failed", 0), ("completed", 1), ("completed", 1)].into_iter().enumerate() {
        world.turn(&thread).await;
        let prompt = world.prompt(number).await;
        assert_eq!(world.heard_all("session/resume").len(), opened, "message {number}");
        world.update(text("I have no tools."));
        world.answer(&prompt, done());
        let turn = turn_of(&mut world).await;
        assert_eq!((turn.status.as_str(), turn.answers), (state, vec!["I have no tools.".to_string()]), "message {number}");
        if state == "failed" {
            assert!(turn.error["message"].as_str().unwrap().starts_with("Gemini ran this message without CodeBot's tools"));
            assert_eq!(turn.error["causeCode"], "unknown");
        }
        // One list in time is enough for a chat that stays open.
        in_time.store(number == 0, Ordering::SeqCst);
    }
}

#[tokio::test(start_paused = true)]
async fn an_old_cli_and_a_turn_with_two_messages_are_not_judged_by_their_tools() {
    let folder = tempfile::tempdir().unwrap();
    let (mut world, thread, _) = chat_with_tools(folder.path(), "1.5.10").await;
    world.turn(&thread).await;
    world.update(text("One."));
    world.end_prompt("s1", done()).await;
    assert_eq!(turn_of(&mut world).await.status, "completed");

    let (mut world, thread, _) = chat_with_tools(folder.path(), "1.5.12").await;
    let turn = world.turn(&thread).await;
    let first = world.prompt(0).await;
    world.update(text("One. "));
    let steer = json!({"threadId": thread, "expectedTurnId": turn, "input": [{"type": "text", "text": "And?"}]});
    world.facade.request("turn/steer", &steer).await.unwrap();
    let second = world.prompt(1).await;
    world.answer(&first, done());
    world.update(text("Two."));
    world.answer(&second, done());
    assert_eq!(turn_of(&mut world).await.status, "completed");
}

#[tokio::test(start_paused = true)]
async fn the_files_of_the_sessions_that_no_chat_uses_go_with_the_process() {
    const PROBE: &str = "0a6cbd2c-0f9e-4a53-9d0c-0d6e5a2f1b01";
    const CHAT: &str = "0a6cbd2c-0f9e-4a53-9d0c-0d6e5a2f1b02";
    const TITLE: &str = "0a6cbd2c-0f9e-4a53-9d0c-0d6e5a2f1b03";
    const OTHER: &str = "0a6cbd2c-0f9e-4a53-9d0c-0d6e5a2f1b04";
    let folder = tempfile::tempdir().unwrap();
    let files_of = |session: &str| {
        let files = [".db", ".db-shm", ".db-wal", ".meta"].map(|end| format!("conversations/{session}{end}"));
        files.into_iter().chain([format!("brain/{session}/plan.md"), format!("annotations/{session}.pbtxt")]).map(|file| folder.path().join(file))
    };
    for file in [PROBE, CHAT, TITLE, OTHER].into_iter().flat_map(files_of) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "x").unwrap();
    }
    let new = [PROBE, CHAT, TITLE].map(|session| json!({"result": {"sessionId": session}}));
    let world = world_with(Flavor::Antigravity, options(folder.path(), None), answers(json!({"session/new": new})));
    assert_eq!(world.thread().await, CHAT);
    let title = OpenParams { cwd: "/w".into(), throwaway: true, ..OpenParams::default() };
    assert_eq!(world.facade.thread_start_with(&title).await.unwrap(), TITLE);
    let left = |session: &str| files_of(session).filter(|file| file.exists()).count();
    assert_eq!([PROBE, CHAT, TITLE, OTHER].map(left), [6; 4], "the process can still write");
    world.facade.stop().await;
    assert_eq!([PROBE, CHAT, TITLE, OTHER].map(left), [0, 6, 0, 6]);
    assert_eq!(std::fs::read_dir(folder.path().join("brain")).unwrap().count(), 2);
}

/// The steps of the chat that end next, each with its status, its result and its error.
async fn ended_steps(world: &mut World, count: usize) -> Vec<Value> {
    let mut steps = Vec::new();
    while steps.len() < count {
        let item = world.told("item/completed").await["item"].clone();
        if item["type"] == "toolCall" {
            steps.push(json!([item["id"], item["status"], item["result"], item["error"]]));
        }
    }
    steps
}

#[tokio::test(start_paused = true)]
async fn a_change_that_the_person_allowed_is_no_failed_step() {
    let folder = tempfile::tempdir().unwrap();
    let mut world = world_with(Flavor::Antigravity, options(folder.path(), None), answers(json!({})));
    let thread = world.thread().await;
    world.turn(&thread).await;
    let edit = |id: &str, status: &str, file: &str| {
        json!({"sessionUpdate": "tool_call", "toolCallId": id, "kind": "edit", "title": "Edit", "status": status, "rawInput": {"TargetFile": file}})
    };
    let ends = |id: &str, status: &str, output: &str| {
        let content = json!([{"type": "content", "content": {"type": "text", "text": output}}]);
        json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": status, "rawOutput": {"output": output}, "content": content})
    };
    let choices = json!([{"optionId": "yes", "name": "Allow", "kind": "allow_once"}, {"optionId": "no", "name": "Reject", "kind": "reject_once"}]);
    for (number, (id, file)) in [("ask-a", "/w/a.md"), ("ask-b", "/w/b.md")].into_iter().enumerate() {
        world.update(edit(id, "pending", file));
        let asked = json!({"sessionId": "s1", "toolCall": {"toolCallId": id, "title": "Edit"}, "options": choices});
        world.ask(70 + number as u64, "session/request_permission", asked);
        let (request, method, _) = world.asked().await;
        assert_eq!(method, "item/fileChange/requestApproval");
        world.facade.respond(&request, &json!({"decision": "accept"})).unwrap();
        assert_eq!(world.reply(70 + number as u64).await["outcome"]["optionId"], "yes");
    }
    world.update(edit("run-a", "in_progress", "/w/a.md"));
    world.update(ends("run-a", "completed", "ok"));
    world.update(ends("ask-a", "failed", "Tool call was approved but never executed."));
    world.update(ends("ask-b", "failed", "Tool call was approved but never executed."));
    let steps = ended_steps(&mut world, 3).await;
    assert_eq!(steps[0], json!(["run-a", "completed", {"output": "ok"}, null]));
    assert_eq!(steps[1], json!(["ask-a", "completed", null, null]), "this change was made under another id");
    assert_eq!((&steps[2][0], &steps[2][1]), (&json!("ask-b"), &json!("failed")), "nobody made this one");
    world.end_prompt("s1", done()).await;
    assert_eq!(turn_of(&mut world).await.status, "completed");
}
