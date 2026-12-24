//! The facade with a hand-made agent in this process: long turns, the questions and notes of the agent, its sandbox, and
//! sessions that it lost. The clock is paused, so hours pass at once.
use codebot_providers::acp::{AcpClient, AcpConfig};
use codebot_providers::acp_facade::{AcpFacade, FacadeEvent, FacadeOptions, MCP_SERVER_FAILED_METHOD};
use codebot_providers::acp_flavor::Flavor;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

struct World {
    facade: AcpFacade,
    events: mpsc::UnboundedReceiver<FacadeEvent>,
    heard: Arc<Mutex<Vec<Value>>>,
    say: mpsc::UnboundedSender<Value>,
}

/// An agent that answers each method in `answers` (a list gives one answer after the other) and leaves the rest to the
/// test.
fn world(flavor: Flavor, confined: bool, answers: Value) -> World {
    let (client_side, agent_side) = tokio::io::duplex(1 << 20);
    let (agent_read, mut agent_write) = tokio::io::split(agent_side);
    let (client_read, client_write) = tokio::io::split(client_side);
    let (say, mut said) = mpsc::unbounded_channel::<Value>();
    let heard: Arc<Mutex<Vec<Value>>> = Arc::default();
    let log = heard.clone();
    let mut answers = answers;
    tokio::spawn(async move {
        let mut lines = BufReader::new(agent_read).lines();
        loop {
            let line = tokio::select! {
                line = lines.next_line() => {
                    let Ok(Some(line)) = line else { return };
                    let message: Value = serde_json::from_str(&line).unwrap();
                    let answer = match message["method"].as_str().and_then(|method| answers.get_mut(method)) {
                        Some(Value::Array(list)) if list.len() > 1 => Some(list.remove(0)),
                        Some(Value::Array(list)) => list.first().cloned(),
                        other => other.cloned(),
                    };
                    let id = message["id"].clone();
                    log.lock().unwrap().push(message);
                    let Some(mut answer) = answer.filter(|_| !id.is_null()) else { continue };
                    answer["jsonrpc"] = json!("2.0");
                    answer["id"] = id;
                    answer
                }
                line = said.recv() => match line {
                    Some(line) => line,
                    None => return,
                },
            };
            if agent_write.write_all(format!("{line}\n").as_bytes()).await.is_err() {
                return;
            }
        }
    });
    let (client, events) = AcpClient::new(AcpConfig {
        executable: String::new(),
        args: Vec::new(),
        extra_env: Vec::new(),
        label: "Agent".into(),
        request_timeout: Duration::from_secs(30),
        prepared: None,
    });
    client.attach(client_read, client_write);
    let options = FacadeOptions { label: "Agent".into(), allow_no_models: true, confined, ..FacadeOptions::default() };
    let (facade, events) = AcpFacade::with_options(client, events, flavor, options);
    World { facade, events, heard, say }
}

fn answers(more: Value) -> Value {
    let capabilities = json!({"loadSession": true, "sessionCapabilities": {"resume": {}, "close": {}, "list": {}}});
    let mut answers = json!({
        "initialize": {"result": {"protocolVersion": 1, "agentCapabilities": capabilities, "authMethods": []}},
        "session/new": [{"result": {"sessionId": "probe"}}, {"result": {"sessionId": "s1"}}, {"result": {"sessionId": "s2"}}],
        "session/close": {"result": {}},
    });
    answers.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    answers
}

fn text(text: &str) -> Value {
    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}})
}

impl World {
    async fn thread(&self) -> String {
        self.facade.initialize().await.unwrap();
        self.facade.thread_start("/w").await.unwrap()
    }

    async fn turn(&self, thread: &str) -> String {
        self.facade.turn_start(thread, "hi").await.unwrap()
    }

    fn update(&self, update: Value) {
        self.note("session/update", json!({"sessionId": "s1", "update": update}));
    }

    fn note(&self, method: &str, params: Value) {
        self.say.send(json!({"jsonrpc": "2.0", "method": method, "params": params})).unwrap();
    }

    fn ask(&self, id: u64, method: &str, params: Value) {
        self.say.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).unwrap();
    }

    /// The first message of the client that passes `test`.
    async fn hears(&self, what: &str, test: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..500 {
            if let Some(message) = self.heard.lock().unwrap().iter().find(|message| test(message)) {
                return message.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the agent never got {what}: {:?}", self.heard.lock().unwrap());
    }

    async fn reply(&self, id: u64) -> Value {
        self.hears("the answer", |message| message["id"] == json!(id) && message.get("method").is_none()).await["result"].clone()
    }

    async fn end_prompt(&self, session: &str, mut answer: Value) {
        let of = session.to_string();
        let prompt = self.hears("the prompt", |message| message["method"] == "session/prompt" && message["params"]["sessionId"] == json!(of)).await;
        answer["jsonrpc"] = json!("2.0");
        answer["id"] = prompt["id"].clone();
        self.say.send(answer).unwrap();
    }

    async fn event<T>(&mut self, what: &str, mut take: impl FnMut(FacadeEvent) -> Option<T>) -> T {
        let mut passed = Vec::new();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(20), self.events.recv()).await;
            let Ok(Some(event)) = event else { panic!("no {what} after {passed:?}") };
            passed.push(format!("{event:?}"));
            if let Some(found) = take(event) {
                return found;
            }
        }
    }

    async fn told(&mut self, method: &str) -> Value {
        self.event(method, |event| match event {
            FacadeEvent::Notification(note) if note.method == method => Some(note.params),
            _ => None,
        })
        .await
    }

    async fn asked(&mut self) -> (String, String, Value) {
        self.event("request", |event| match event {
            FacadeEvent::Request { id, method, params } => Some((id, method, params)),
            _ => None,
        })
        .await
    }

    async fn given_up(&mut self) -> (String, bool) {
        self.event("cancelled request", |event| match event {
            FacadeEvent::RequestCancelled { id, provider_stopped_waiting } => Some((id, provider_stopped_waiting)),
            _ => None,
        })
        .await
    }

    /// The status of the turn that ends next, and the text of its `error` note.
    async fn ended(&mut self) -> (String, Value) {
        let mut error = Value::Null;
        self.event("end of the turn", |event| match event {
            FacadeEvent::Notification(note) if note.method == "error" => {
                error = note.params["message"].clone();
                None
            }
            FacadeEvent::Notification(note) if note.method == "turn/completed" => {
                Some((note.params["turn"]["status"].as_str().unwrap().to_string(), error.clone()))
            }
            _ => None,
        })
        .await
    }

    async fn exit(&mut self) -> String {
        self.event("exit", |event| match event {
            FacadeEvent::Exit { message, .. } => Some(message),
            _ => None,
        })
        .await
    }

    async fn resume(&self) -> Result<Value, String> {
        self.facade.request("thread/resume", &json!({"threadId": "s1", "cwd": "/w"})).await.map_err(|error| error.to_string())
    }
}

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
