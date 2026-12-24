//! Gemini (the Antigravity CLI) on the facade: the failures that it sends as answers, its sign-in and usage limits, a
//! stop, messages into a running turn, and silent turns.
#[path = "support/acp_world.rs"]
mod acp_world;

use acp_world::{World, answers, text, world_with};
use codebot_providers::acp_facade::{FacadeEvent, FacadeOptions, MCP_SERVER_FAILED_METHOD};
use codebot_providers::acp_flavor::Flavor;
use codebot_providers::acp_gemini::GeminiOptions;
use codebot_providers::antigravity_usage::AntigravityAccount;
use codebot_providers::codex::ClientError;
use codebot_providers::kimi::HttpReply;
use codebot_providers::usage_http::UsagePost;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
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
    std::fs::create_dir(folder.path().join("log")).unwrap();
    let line = "Sending user message to conversation s1\nagent executor error: Error 429, Message: Too many requests, Status: RESOURCE_EXHAUSTED";
    std::fs::write(folder.path().join("log/a.log"), line).unwrap();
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
