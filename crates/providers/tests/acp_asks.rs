//! The facade with a hand-made agent in this process: long turns, the questions and notes of the agent, its sandbox, and
//! sessions that it lost. The clock is paused, so hours pass at once.
#[path = "support/acp_world.rs"]
mod acp_world;

use acp_world::{World, answers, text, world, world_with};
use codebot_providers::acp_facade::{FacadeEvent, FacadeOptions, MCP_SERVER_FAILED_METHOD};
use codebot_providers::acp_flavor::Flavor;
use serde_json::{Value, json};
use std::time::Duration;

#[tokio::test(start_paused = true)]
async fn a_turn_may_work_for_hours() {
    let mut world = world(Flavor::Custom, false, answers(json!({})));
    let thread = world.thread().await;
    world.turn(&thread).await;
    for part in 0..75 {
        tokio::time::sleep(Duration::from_secs(4 * 60)).await;
        world.update(text(&format!("part {part}")));
    }
    world.end_prompt("s1", json!({"result": {"stopReason": "end_turn"}})).await;
    assert_eq!(world.ended().await, ("completed".into(), Value::Null));
}

#[tokio::test(start_paused = true)]
async fn an_agent_may_need_the_time_that_the_app_gives_for_its_start() {
    let slow = |limit: Option<Duration>| async move {
        let mut late = answers(json!({}));
        let answer = late.as_object_mut().unwrap().remove("initialize").unwrap();
        let world = world(Flavor::Custom, false, late);
        let start = async { world.facade.request_with_timeout("initialize", &json!({}), limit).await };
        let agent = async {
            let asked = world.hears("initialize", |message| message["method"] == "initialize").await;
            tokio::time::sleep(Duration::from_secs(100)).await;
            let mut answer = answer;
            answer["jsonrpc"] = json!("2.0");
            answer["id"] = asked["id"].clone();
            world.say.send(answer).unwrap();
        };
        tokio::join!(start, agent).0.map_err(|error| error.to_string())
    };
    assert_eq!(slow(Some(Duration::from_secs(180))).await, Ok(json!({})));
    assert!(slow(None).await.unwrap_err().contains("timed out"));
}

#[tokio::test(start_paused = true)]
async fn a_long_chat_opens_while_the_agent_writes_and_a_silent_agent_ends() {
    let mut world = world(Flavor::Kimi, false, answers(json!({})));
    world.facade.initialize().await.unwrap();
    let agent = async {
        let asked = world.hears("the chat", |message| message["method"] == "session/resume").await;
        for part in 0..20 {
            tokio::time::sleep(Duration::from_secs(60)).await;
            world.update(text(&format!("part {part}")));
        }
        world.say.send(json!({"jsonrpc": "2.0", "id": asked["id"], "result": {}})).unwrap();
    };
    let (opened, ()) = tokio::join!(world.resume(), agent);
    assert_eq!(opened, Ok(json!({"thread": {"id": "s1"}})));

    let silent = world.facade.request("thread/resume", &json!({"threadId": "s2", "cwd": "/w"})).await.unwrap_err().to_string();
    assert_eq!(silent, "Agent did not answer in time, so CodeBot ended its process.");
    assert_eq!(world.exit().await, silent);
}

#[tokio::test(start_paused = true)]
async fn the_questions_of_grok_reach_the_user() {
    let mut world = world(Flavor::Grok, false, answers(json!({})));
    let thread = world.thread().await;
    let turn = world.turn(&thread).await;
    let questions = json!([{"question": "Which color?", "options": [{"label": "Red"}, {"label": "Blue"}]}]);
    world.ask(71, "_x.ai/ask_user_question", json!({"sessionId": "s1", "toolCallId": "call-1", "questions": questions}));
    let (id, method, params) = world.asked().await;
    assert_eq!((method.as_str(), &params["threadId"], &params["turnId"]), ("item/tool/requestUserInput", &json!("s1"), &json!(turn)));
    assert_eq!((&params["questions"][0]["id"], &params["questions"][0]["question"]), (&json!("question-0"), &json!("Which color?")));
    world.facade.respond(&id, &json!({"answers": {"question-0": {"answers": ["Red"]}}})).unwrap();
    assert_eq!(world.reply(71).await, json!({"outcome": "accepted", "answers": {"Which color?": "Red"}, "annotations": {}}));

    world.ask(72, "x.ai/exit_plan_mode", json!({"sessionId": "s1", "toolCallId": "call-2", "planContent": "1. Paint it."}));
    let (id, _, params) = world.asked().await;
    assert_eq!(params["questions"][0]["question"], "1. Paint it.");
    world.facade.respond(&id, &json!({"answers": {"question-0": {"answers": ["Approve"]}}})).unwrap();
    assert_eq!(world.reply(72).await, json!({"outcome": "approved"}));

    world.ask(73, "x.ai/unknown", json!({"sessionId": "s1"}));
    let refused = world.hears("a refusal", |message| message["id"] == json!(73)).await;
    assert_eq!(refused["error"]["code"], -32601);
}

#[tokio::test(start_paused = true)]
async fn grok_gets_a_message_in_its_turn_and_one_that_it_did_not_read_comes_back() {
    let took = json!({"result": {}});
    let refused = json!({"error": {"code": -32603, "message": "no turn"}});
    let mut world = world(Flavor::Grok, false, answers(json!({"_x.ai/interject": [took, refused, took]})));
    let thread = world.thread().await;
    assert_eq!(world.facade.request("model/list", &json!({"codebotStartModels": true})).await.unwrap()["steersTurns"], true);
    let turn = world.turn(&thread).await;
    let steer = |id: &str| {
        let input = json!([{"type": "text", "text": format!("go {id}"), "text_elements": []}]);
        json!({"threadId": "s1", "expectedTurnId": turn, "clientUserMessageId": id, "input": input})
    };
    world.facade.request("turn/steer", &steer("left")).await.unwrap();
    let sent = world.hears("the message", |message| message["method"] == "_x.ai/interject").await;
    let content = json!([{"type": "text", "text": "go left"}]);
    assert_eq!(sent["params"], json!({"sessionId": "s1", "text": "go left", "interjectionId": "left", "content": content}));
    world.update(json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "I go left."}}));
    world.told("item/agentMessage/delta").await;
    world.facade.request("turn/steer", &steer("up")).await.unwrap_err();
    world.facade.request("turn/steer", &steer("right")).await.unwrap();
    world.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "completed"}));
    world.end_prompt("s1", json!({"result": {"stopReason": "end_turn"}})).await;
    let done = world.told("turn/completed").await;
    assert_eq!((&done["turn"]["status"], &done["turn"]["unreadSteers"]), (&json!("completed"), &json!(["right"])));
}

#[tokio::test(start_paused = true)]
async fn the_account_and_the_limits_of_grok_come_from_its_own_requests() {
    let period = json!({"type": "weekly", "start": "2026-12-20T00:00:00Z", "end": "2026-12-27T00:00:00Z"});
    let world = world(
        Flavor::Grok,
        false,
        answers(json!({
            "_x.ai/auth/info": [{"result": {"email": "a@example.com"}}, {"error": {"code": -32601, "message": "Method not found"}}],
            "_x.ai/billing": [
                {"result": {"config": {"currentPeriod": period, "creditUsagePercent": 12}}},
                {"error": {"code": -32603, "message": "no billing"}},
            ],
        })),
    );
    world.facade.initialize().await.unwrap();
    let read = |method: &'static str| world.facade.request(method, &Value::Null);
    assert_eq!(read("account/read").await.unwrap()["account"]["email"], "a@example.com");
    let limits = read("account/rateLimits/read").await.unwrap();
    assert_eq!(limits["rateLimits"]["secondary"], json!({"usedPercent": 12, "windowDurationMins": 10080, "resetsAt": 1798329600}));
    assert_eq!(read("account/read").await.unwrap()["account"]["email"], Value::Null, "a failed read shows no address");
    assert!(read("account/rateLimits/read").await.unwrap_err().to_string().contains("no billing"));
}

#[tokio::test(start_paused = true)]
async fn a_question_goes_away_when_the_agent_does_not_wait_for_it() {
    let mut world = world(Flavor::Grok, false, answers(json!({})));
    let thread = world.thread().await;
    world.turn(&thread).await;
    world.update(json!({"sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "Ask", "status": "in_progress"}));
    world.ask(71, "x.ai/ask_user_question", json!({"sessionId": "s1", "toolCallId": "call-1", "questions": [{"question": "Which color?"}]}));
    let (id, ..) = world.asked().await;
    world.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "failed"}));
    assert_eq!(world.given_up().await, (id.clone(), true));
    assert_eq!(world.reply(71).await, json!({"outcome": "cancelled"}));
    assert!(world.facade.respond(&id, &json!({})).is_err());
}

#[tokio::test(start_paused = true)]
async fn a_stop_answers_the_open_card_of_the_agent() {
    let mut world = world(Flavor::Custom, false, answers(json!({})));
    let thread = world.thread().await;
    world.turn(&thread).await;
    let options = json!([{"optionId": "yes", "name": "Allow", "kind": "allow_once"}, {"optionId": "no", "name": "Reject", "kind": "reject_once"}]);
    let call = json!({"toolCallId": "call-1", "kind": "execute", "title": "rm -r build", "rawInput": {"command": "rm -r build"}});
    world.ask(71, "session/request_permission", json!({"sessionId": "s1", "toolCall": call, "options": options}));
    let (id, ..) = world.asked().await;
    world.facade.request("turn/interrupt", &json!({"threadId": "s1"})).await.unwrap();
    assert_eq!(world.reply(71).await, json!({"outcome": {"outcome": "cancelled"}}));
    assert_eq!(world.given_up().await, (id, false));
    world.end_prompt("s1", json!({"result": {"stopReason": "cancelled"}})).await;
    assert_eq!(world.ended().await.0, "interrupted");
}

#[tokio::test(start_paused = true)]
async fn an_agent_in_its_sandbox_asks_only_for_what_leaves_it() {
    for confined in [true, false] {
        let mut world = world(Flavor::Custom, confined, answers(json!({})));
        let thread = world.thread().await;
        world.turn(&thread).await;
        let options = json!([{"optionId": "always", "name": "Always", "kind": "allow_always"}, {"optionId": "once", "name": "Allow", "kind": "allow_once"}]);
        let ask = |id: u64, kind: &str| {
            let call = json!({"toolCallId": format!("call-{id}"), "kind": kind, "title": kind, "rawInput": {"command": "ls", "path": "/etc/hosts"}});
            world.ask(id, "session/request_permission", json!({"sessionId": "s1", "toolCall": call, "options": options}));
        };
        ask(71, "execute");
        ask(72, "edit");
        if confined {
            assert_eq!(world.reply(71).await, json!({"outcome": {"outcome": "selected", "optionId": "once"}}));
        } else {
            assert_eq!(world.asked().await.1, "item/commandExecution/requestApproval");
        }
        assert_eq!(world.asked().await.1, "item/fileChange/requestApproval");
    }
}

#[tokio::test(start_paused = true)]
async fn the_user_sees_that_the_agent_tries_again() {
    let mut grok = world(Flavor::Grok, false, answers(json!({})));
    let thread = grok.thread().await;
    grok.turn(&thread).await;
    let retry = json!({"sessionUpdate": "retry_state", "type": "retrying", "error_type": "http", "attempt": 2, "max_retries": 5});
    grok.note("_x.ai/session_notification", json!({"sessionId": "s1", "update": retry}));
    assert_eq!(grok.told("codebot/turn-progress").await["detail"], "Agent cannot connect to its server. Retry 2 of 5.");
    grok.update(text("Here I am."));
    assert_eq!(grok.told("codebot/turn-progress").await["detail"], "Agent gets answers from its server again.");

    let mut opencode = world(Flavor::OpenCode, false, answers(json!({})));
    let thread = opencode.thread().await;
    opencode.turn(&thread).await;
    let retry = json!({"attempt": 3, "error": {"type": "provider.transport", "message": "connection refused"}});
    opencode.update(json!({"sessionUpdate": "session_info_update", "_meta": {"opencode/retry": retry}}));
    assert_eq!(opencode.told("codebot/turn-progress").await["detail"], "Agent cannot connect to the model provider. It tries again: attempt 2.");
}

#[tokio::test(start_paused = true)]
async fn an_error_that_copilot_sends_as_an_answer_is_an_error() {
    let mut world = world(Flavor::Copilot, false, answers(json!({})));
    let thread = world.thread().await;
    let asked = world.hears("initialize", |message| message["method"] == "initialize").await;
    assert_eq!(asked["params"]["clientCapabilities"]["_meta"]["github.com/copilot"]["events"], json!(["session.error", "session.info"]));
    world.turn(&thread).await;
    let event = |kind: &str, data: Value| world.note("_github.com/copilot/sessionEvent", json!({"sessionId": "s1", "type": kind, "data": data}));
    event("session.info", json!({"infoType": "model_retry", "message": "Trying again"}));
    world.update(text("Info: Trying again"));
    assert_eq!(world.told("codebot/turn-progress").await["detail"], "The model provider is busy or has an error. Agent tries again: attempt 1.");
    world.note("_github.com/copilot/sessionEvent", json!({"sessionId": "s1", "type": "session.error", "data": {"message": "The model is gone"}}));
    world.update(text("Error: The model is gone"));
    world.end_prompt("s1", json!({"result": {"stopReason": "end_turn"}})).await;
    let (status, error) = world.ended().await;
    assert_eq!((status.as_str(), error), ("failed", json!("The model is gone")));
}

#[tokio::test(start_paused = true)]
async fn a_server_of_the_settings_that_did_not_start_is_told_to_the_app() {
    let mut world = world(Flavor::Grok, false, answers(json!({})));
    world.thread().await;
    let failure = json!({"sessionId": "s1", "name": "notes", "status": "unavailable", "reason": "handshake_failed", "detail": "spawn ENOENT"});
    world.note("_x.ai/mcp/server_status", failure);
    assert_eq!(world.told(MCP_SERVER_FAILED_METHOD).await, json!({"threadId": "s1", "name": "notes", "reason": "spawn ENOENT"}));
}

#[tokio::test(start_paused = true)]
async fn a_chat_that_hermes_does_not_have_any_more_is_not_opened_as_an_empty_one() {
    let gone = world(Flavor::Hermes, false, answers(json!({"session/load": {"result": {"configOptions": []}}, "session/resume": {"result": {}}})));
    assert_eq!(gone.resume().await, Err("ACP session not found: s1".into()));
    assert!(!gone.heard.lock().unwrap().iter().any(|message| message["method"] == "session/resume"));

    let modes = json!({"currentModeId": "default", "availableModes": []});
    let kept = world(Flavor::Hermes, false, answers(json!({"session/load": {"result": {"modes": modes}}})));
    assert_eq!(kept.resume().await, Ok(json!({"thread": {"id": "s1"}})));

    let busy = json!({"error": {"code": -32603, "message": "Internal error", "data": {"details": "session_busy"}}});
    let busy = world(Flavor::Hermes, false, answers(json!({"session/load": busy})));
    assert!(busy.resume().await.is_err_and(|error| error != "ACP session not found: s1"));
}

#[tokio::test(start_paused = true)]
async fn a_chat_that_grok_lost_is_looked_up_in_its_list() {
    let lost = json!({"error": {"code": -32603, "message": "Internal error", "data": {"code": "FS_NOT_FOUND"}}});
    let listed = |sessions: Value| answers(json!({"session/resume": lost, "session/list": {"result": {"sessions": sessions}}}));
    let gone = world(Flavor::Grok, false, listed(json!([{"sessionId": "other", "cwd": "/w"}])));
    assert_eq!(gone.resume().await, Err("ACP session not found: s1".into()));
    let still_there = world(Flavor::Grok, false, listed(json!([{"sessionId": "s1", "cwd": "/w"}])));
    assert!(still_there.resume().await.is_err_and(|error| error != "ACP session not found: s1"));
}

#[tokio::test(start_paused = true)]
async fn a_hermes_process_that_refuses_every_message_ends_when_no_other_chat_works() {
    let refused = json!({"error": {"code": -32603, "message": "Internal error", "data": {"details": "invalid_params"}}});
    let mut world = world(Flavor::Hermes, false, answers(json!({})));
    let first = world.thread().await;
    world.turn(&first).await;
    world.update(text("Hello"));
    world.end_prompt("s1", json!({"result": {"stopReason": "end_turn"}})).await;
    assert_eq!(world.ended().await.0, "completed");

    let second = world.facade.thread_start("/w").await.unwrap();
    world.turn(&second).await;
    world.heard.lock().unwrap().retain(|message| message["params"]["sessionId"] != "s1");
    world.turn(&first).await;
    world.end_prompt("s1", refused.clone()).await;
    assert_eq!(world.ended().await.0, "failed");
    tokio::time::sleep(Duration::from_secs(5)).await;
    while let Ok(event) = world.events.try_recv() {
        assert!(!matches!(event, FacadeEvent::Exit { .. }), "the other chat still works");
    }
    world.end_prompt("s2", refused).await;
    assert_eq!(world.ended().await.0, "failed");
    assert_eq!(world.exit().await, "Agent refused a message, so CodeBot ended its process. Send your message again.");
}

#[tokio::test(start_paused = true)]
async fn a_chat_stays_open_while_its_subagent_works_in_the_background() {
    let mut world = world(Flavor::OpenCode, false, answers(json!({"session/list": {"result": {"sessions": []}}})));
    let thread = world.thread().await;
    world.turn(&thread).await;
    let input = json!({"description": "Count", "prompt": "Count the files", "background": true});
    world.update(json!({"sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "task", "status": "in_progress", "rawInput": input}));
    let child = json!({"rootSessionId": "s1", "parentSessionId": "s1", "childSessionId": "child-1", "title": "Count", "depth": 1, "type": "status"});
    let child_is = |world: &World, status: &str| {
        let mut child = child.clone();
        child["status"] = json!(status);
        world.note("opencode/session/child_update", child);
    };
    child_is(&world, "running");
    assert_eq!(world.told("turn/subagents/updated").await["subagents"][0]["background"], json!(true));
    let output = json!({"metadata": {"status": "running", "sessionID": "child-1"}});
    world.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "completed", "rawOutput": output}));
    world.update(text("It counts."));
    world.end_prompt("s1", json!({"result": {"stopReason": "end_turn"}})).await;
    assert_eq!(world.ended().await.0, "completed");

    let closed = |world: &World| {
        world.heard.lock().unwrap().iter().any(|message| message["method"] == "session/close" && message["params"]["sessionId"] == "s1")
    };
    tokio::time::sleep(Duration::from_secs(2 * 60 * 60)).await;
    assert!(!closed(&world), "the chat closed under its subagent");
    assert!(world.facade.runs_background_work());
    child_is(&world, "completed");
    tokio::time::sleep(Duration::from_secs(2 * 60 * 60)).await;
    assert!(!world.facade.runs_background_work());
    assert!(closed(&world), "an idle chat stays open");
}

#[tokio::test(start_paused = true)]
async fn a_chat_that_the_agent_lost_is_forgotten_so_that_a_new_one_can_open() {
    let lost = json!({"error": {"code": -32002, "message": "Resource not found", "data": {"uri": "s1"}}});
    let mut in_turn = world(Flavor::Custom, false, answers(json!({})));
    let thread = in_turn.thread().await;
    in_turn.turn(&thread).await;
    in_turn.end_prompt("s1", lost.clone()).await;
    assert_eq!(in_turn.ended().await.0, "failed");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(in_turn.facade.turn_start(&thread, "hi").await.unwrap_err().to_string(), "Unknown ACP session: s1");

    let models = json!({"availableModels": [{"modelId": "small", "name": "Small"}, {"modelId": "large", "name": "Large"}], "currentModelId": "small"});
    let opened = json!([{"result": {"sessionId": "probe", "models": models}}, {"result": {"sessionId": "s1", "models": models}}]);
    let at_start = world(Flavor::Custom, false, answers(json!({"session/new": opened, "session/set_model": lost})));
    at_start.thread().await;
    let input = json!([{"type": "text", "text": "hi"}]);
    let turn = json!({"threadId": "s1", "input": input, "model": "large"});
    assert_eq!(at_start.facade.request("turn/start", &turn).await.unwrap_err().to_string(), "ACP session not found: s1");
    assert_eq!(at_start.facade.request("turn/start", &turn).await.unwrap_err().to_string(), "Unknown ACP session: s1");
}

/// Before, a picture of Grok was only a tool step in the chat, without the picture.
#[tokio::test(start_paused = true)]
async fn the_pictures_and_videos_of_grok_show_as_files() {
    let mut world = world(Flavor::Grok, false, answers(json!({})));
    let thread = world.thread().await;
    world.turn(&thread).await;
    let made = json!({"type": "ImageToVideo", "path": "/files/1.mp4"});
    world.update(json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Video", "status": "in_progress",
        "_meta": {"x.ai/tool": {"name": "image_to_video"}}, "rawInput": {"prompt": "A red apple rolls", "duration": 6}}));
    assert_eq!(
        world.told("item/started").await["item"],
        json!({"id": "c1", "type": "videoGeneration", "status": "in_progress", "prompt": "A red apple rolls", "duration": 6})
    );
    world.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed", "rawOutput": made}));
    let item = world.told("item/completed").await["item"].clone();
    assert_eq!((&item["type"], &item["status"], &item["saved_path"]), (&json!("videoGeneration"), &json!("completed"), &json!("/files/1.mp4")));
    world.update(json!({"sessionUpdate": "tool_call", "toolCallId": "c2", "title": "ls", "status": "completed", "rawOutput": "a.txt"}));
    assert_eq!(world.told("item/completed").await["item"]["type"], "toolCall");
}

/// A one-shot client runs no tools, and the one for pictures and videos runs only Grok's media tools.
#[tokio::test(start_paused = true)]
async fn a_client_for_pictures_allows_only_the_media_tools() {
    for (media, answer) in [(false, json!({"outcome": "cancelled"})), (true, json!({"outcome": "selected", "optionId": "once"}))] {
        let options = FacadeOptions { label: "Grok".into(), grok: true, profile_generation: true, media_generation: media, ..FacadeOptions::default() };
        let world = world_with(Flavor::Grok, options, answers(json!({})));
        let thread = world.thread().await;
        world.turn(&thread).await;
        let choices = json!([{"optionId": "always", "kind": "allow_always"}, {"optionId": "once", "kind": "allow_once"}]);
        let ask = |id: u64, title: &str| {
            let call = json!({"toolCallId": title, "title": title, "kind": "other"});
            world.ask(id, "session/request_permission", json!({"sessionId": "s1", "toolCall": call, "options": choices}));
        };
        ask(71, "image_gen");
        ask(72, "run_terminal_command");
        assert_eq!(world.reply(71).await["outcome"], answer);
        assert_eq!(world.reply(72).await["outcome"], json!({"outcome": "cancelled"}));
    }
}
