//! The session level of the ACP facade against the TypeScript client: model discovery, resume and load,
//! history, MCP servers, steering by prompt and the stall clock. Each scenario of
//! `tests/ts/record-acp-session.ts` recorded the wire (`tests/fixtures/ts-session-<name>.jsonl`), the
//! events the TS client emitted and what each request answered (`ts-session-<name>.json`). Here the
//! facade runs the same operations against a task that plays the recorded agent: every line the facade
//! writes must equal the recorded one, and its events and answers must equal the recorded ones.

use std::time::Duration;

use codebot_providers::acp::{AcpClient, AcpConfig};
use codebot_providers::acp_facade::{AcpFacade, FacadeEvent, FacadeOptions};
use codebot_providers::acp_flavor::{Flavor, custom_agent_flavor};
use codebot_providers::acp_mcp::{McpForm, acp_mcp_servers};
use regex::Regex;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::UnboundedReceiver;

type Events = UnboundedReceiver<FacadeEvent>;

struct Run {
    facade: AcpFacade,
    events: Events,
    results: Vec<Value>,
    seen: Vec<Value>,
    /// Questions the facade asked and nobody answered yet: (method, request id).
    open: Vec<(String, String)>,
}

fn event_json(event: &FacadeEvent) -> Option<Value> {
    Some(match event {
        FacadeEvent::Notification(n) => json!({"event": "notification", "method": n.method, "params": n.params}),
        FacadeEvent::Diagnostic(message) => json!({"event": "diagnostic", "message": message}),
        FacadeEvent::Request { method, params, .. } => json!({"event": "request", "method": method, "params": params}),
        FacadeEvent::RequestCancelled { .. } => json!({"event": "requestCancelled"}),
        FacadeEvent::Exit { message, .. } => json!({"event": "exit", "message": message}),
    })
}

impl Run {
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let mut answer = match self.facade.request(method, &params).await {
            Ok(result) => json!({"method": method, "ok": true, "result": result}),
            Err(error) => json!({"method": method, "ok": false, "error": error.to_string()}),
        };
        if method.starts_with("codebot/sessionSettings") || matches!(method, "codebot/releaseThread" | "codebot/releaseIdle" | "codebot/usageText") {
            // The recorder keeps the arguments of these client methods next to the method name.
            let mut with = json!({"method": method, "params": params});
            with.as_object_mut().unwrap().extend(answer.as_object().unwrap().iter().filter(|(k, _)| *k != "method").map(|(k, v)| (k.clone(), v.clone())));
            answer = with;
        }
        self.drain();
        self.results.push(answer.clone());
        answer
    }

    fn take(&mut self, event: &FacadeEvent) {
        if let FacadeEvent::Request { id, method, .. } = event {
            self.open.push((method.clone(), id.clone()));
        }
        self.seen.extend(event_json(event));
    }

    fn drain(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.take(&event);
        }
    }

    /// Answer the oldest open question of `method` (waiting for it to arrive).
    async fn answer(&mut self, method: &str, result: Value) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            self.drain();
            if let Some(at) = self.open.iter().position(|(m, _)| m == method) {
                let (_, id) = self.open.remove(at);
                self.facade.respond(&id, &result).unwrap();
                return;
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let event = tokio::time::timeout(left, self.events.recv()).await.expect("timed out waiting for a question").expect("event stream closed");
            self.take(&event);
        }
    }

    /// Wait until `count` turns completed, then let the turn state settle.
    async fn done(&mut self, count: usize) {
        loop {
            self.drain();
            if self.seen.iter().filter(|e| Run::completed(e)).count() >= count {
                break;
            }
            let event = tokio::time::timeout(Duration::from_secs(10), self.events.recv()).await.expect("timed out waiting for a turn").expect("event stream closed");
            self.take(&event);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    /// Wait until an event matching `test` arrived (all events up to it are kept).
    async fn wait(&mut self, test: impl Fn(&Value) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            self.drain();
            if self.seen.iter().any(&test) {
                return;
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let event = tokio::time::timeout(left, self.events.recv()).await.expect("timed out waiting for an event").expect("event stream closed");
            self.take(&event);
        }
    }

    /// Wait until the events seen so far pass `test`.
    async fn until(&mut self, test: impl Fn(&[Value]) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            self.drain();
            if test(&self.seen) {
                return;
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let event = tokio::time::timeout(left, self.events.recv()).await.expect("timed out waiting for events").expect("event stream closed");
            self.take(&event);
        }
    }

    fn completed(event: &Value) -> bool {
        event["event"] == "notification" && event["method"] == "turn/completed"
    }
}

fn normalize(value: &Value) -> Value {
    let uuid = Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap();
    let millis = Regex::new(r"\d+ ms").unwrap();
    let time = Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z").unwrap();
    let fixtures = format!("{}/tests/fixtures/img", env!("CARGO_MANIFEST_DIR"));
    let text = value.to_string().replace(&fixtures, "/FIX/img");
    let text = uuid.replace_all(&text, "<uuid>");
    let text = millis.replace_all(&text, "N ms");
    let text = time.replace_all(&text, "<time>");
    serde_json::from_str(&text).unwrap()
}

/// Plays the agent side of a recorded trace. Returns when the facade has written every recorded line.
async fn play(trace: &'static str, agent_io: tokio::io::DuplexStream) {
    let (read, mut write) = tokio::io::split(agent_io);
    let mut lines = BufReader::new(read).lines();
    let mut ids: std::collections::HashMap<String, Value> = Default::default();
    let mut answered_before = false;
    for line in trace.lines().filter(|l| !l.trim().is_empty()) {
        let entry: Value = serde_json::from_str(line).unwrap();
        let mut msg = entry["msg"].clone();
        match entry["dir"].as_str().unwrap() {
            "out" => {
                let wire = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                    .await
                    .unwrap_or_else(|_| panic!("the facade did not write {msg}"))
                    .unwrap()
                    .unwrap_or_else(|| panic!("the facade closed before it wrote {msg}"));
                let mut got: Value = serde_json::from_str(&wire).unwrap();
                if let Some(id) = got.get("id").cloned() {
                    ids.insert(msg["id"].to_string(), id);
                }
                for message in [&mut got, &mut msg] {
                    message.as_object_mut().unwrap().remove("id");
                }
                assert_eq!(normalize(&got), normalize(&msg), "the facade wrote another line than the TS client");
            }
            "in" => {
                // An update that follows an answer came later (the scripted agent waits 60 ms): the
                // facade must have finished the turn when it arrives.
                if msg.get("method").is_some() && answered_before {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                }
                answered_before = msg.get("method").is_none();
                if msg.get("method").is_none() {
                    msg["id"] = ids.get(&msg["id"].to_string()).cloned().unwrap_or_else(|| msg["id"].clone());
                }
                write.write_all(format!("{msg}\n").as_bytes()).await.unwrap();
            }
            "respond" => {
                // The facade answers a request of the agent (the same id the agent sent).
                let wire = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                    .await
                    .unwrap_or_else(|_| panic!("the facade did not answer {msg}"))
                    .unwrap()
                    .unwrap_or_else(|| panic!("the facade closed before it answered {msg}"));
                let got: Value = serde_json::from_str(&wire).unwrap();
                assert_eq!(normalize(&got), normalize(&msg), "the facade answered differently than the TS client");
            }
            _ => {}
        }
    }
    // Nothing else may follow.
    if let Ok(Ok(Some(extra))) = tokio::time::timeout(Duration::from_millis(300), lines.next_line()).await {
        panic!("the facade wrote a line the TS client did not: {extra}");
    }
}

async fn scenario(name: &str, flavor: Flavor, options: FacadeOptions) -> (Run, tokio::task::JoinHandle<()>) {
    let trace: &'static str = Box::leak(std::fs::read_to_string(format!("{}/tests/fixtures/ts-session-{name}.jsonl", env!("CARGO_MANIFEST_DIR"))).unwrap().into_boxed_str());
    let (client_side, agent_side) = tokio::io::duplex(1 << 20);
    let (client_read, client_write) = tokio::io::split(client_side);
    let (client, events) = AcpClient::new(AcpConfig {
        executable: String::new(),
        args: Vec::new(),
        extra_env: Vec::new(),
        label: "fake".into(),
        request_timeout: Duration::from_secs(10),
        prepared: None,
    });
    client.attach(client_read, client_write);
    let (facade, out) = AcpFacade::with_options(client, events, flavor, FacadeOptions { label: "fake".into(), ..options });
    let agent = tokio::spawn(play(trace, agent_side));
    (Run { facade, events: out, results: Vec::new(), seen: Vec::new(), open: Vec::new() }, agent)
}

fn recorded(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(format!("{}/tests/fixtures/ts-session-{name}.json", env!("CARGO_MANIFEST_DIR"))).unwrap()).unwrap()
}

async fn finish(name: &str, mut run: Run, agent: tokio::task::JoinHandle<()>) {
    tokio::time::sleep(Duration::from_millis(100)).await;
    run.drain();
    agent.await.expect("the recorded exchange did not complete");
    let want = recorded(name);
    assert_eq!(normalize(&Value::Array(run.results)), normalize(&want["results"]), "{name}: answers differ");
    assert_eq!(normalize(&Value::Array(run.seen)), normalize(&want["events"]), "{name}: events differ");
}

fn options() -> FacadeOptions {
    FacadeOptions { discovery_cwd: "/w/disc".into(), allow_no_models: true, sign_in_message: "sign in".into(), ..FacadeOptions::default() }
}

const INIT: &str = r#"{"clientInfo": {"name": "codebot", "title": "CodeBot", "version": "0.1.0"}}"#;

async fn discovery(name: &str) {
    let (mut run, agent) = scenario(name, custom_agent_flavor("fake"), options()).await;
    run.call("initialize", serde_json::from_str(INIT).unwrap()).await;
    run.call("model/list", json!({"includeHidden": false})).await;
    finish(name, run, agent).await;
}

#[tokio::test]
async fn discovery_with_effort_sweep() {
    discovery("discover-config").await;
}

#[tokio::test]
async fn discovery_from_listed_models() {
    discovery("discover-listed").await;
}

#[tokio::test]
async fn discovery_without_models() {
    discovery("discover-empty").await;
}

async fn resume(name: &str, id: &str) {
    let (mut run, agent) = scenario(name, custom_agent_flavor("fake"), options()).await;
    run.call("initialize", serde_json::from_str(INIT).unwrap()).await;
    run.call("thread/start", json!({"cwd": "/w", "runtimeWorkspaceRoots": ["/w"]})).await;
    run.call("thread/resume", json!({"threadId": id, "cwd": "/w", "runtimeWorkspaceRoots": ["/w"]})).await;
    finish(name, run, agent).await;
}

#[tokio::test]
async fn resume_by_load() {
    resume("resume-load", "old-1").await;
}

#[tokio::test]
async fn resume_by_resume_capability() {
    resume("resume-resume", "old-1").await;
}

#[tokio::test]
async fn resume_of_a_missing_session() {
    resume("resume-missing", "gone-1").await;
}

#[tokio::test]
async fn resume_when_the_agent_cannot() {
    resume("resume-unsupported", "old-1").await;
}

#[tokio::test]
async fn history_is_replayed_into_turns() {
    let (mut run, agent) = scenario("history", custom_agent_flavor("fake"), options()).await;
    run.call("initialize", serde_json::from_str(INIT).unwrap()).await;
    run.call("thread/read", json!({"threadId": "old-1", "includeTurns": true, "cwd": "/w", "codebotBridgeServers": history_bridge()})).await;
    finish("history", run, agent).await;
}

fn history_bridge() -> Value {
    let server = |name: &str| json!({"type": "http", "name": name, "url": "http://127.0.0.1:0/mcp", "headers": [{"name": "Authorization", "value": "Bearer <token>"}]});
    json!([server("codebot"), server("codebot_browser")])
}

#[tokio::test]
async fn history_of_an_open_session_is_not_loaded_again() {
    let (mut run, agent) = scenario("history-held", custom_agent_flavor("fake"), options()).await;
    run.call("initialize", serde_json::from_str(INIT).unwrap()).await;
    run.call("thread/resume", json!({"threadId": "old-1", "cwd": "/w", "runtimeWorkspaceRoots": ["/w", "/w/lib"]})).await;
    run.call("thread/read", json!({"threadId": "old-1", "includeTurns": true, "cwd": "/w", "codebotBridgeServers": history_bridge()})).await;
    finish("history-held", run, agent).await;
}

#[tokio::test]
async fn history_of_a_missing_session_is_empty() {
    let (mut run, agent) = scenario("history-missing", custom_agent_flavor("fake"), options()).await;
    run.call("initialize", serde_json::from_str(INIT).unwrap()).await;
    run.call("thread/read", json!({"threadId": "gone-1", "includeTurns": true, "cwd": "/w", "codebotBridgeServers": history_bridge()})).await;
    finish("history-missing", run, agent).await;
}

fn usable(name: &str, extra: Value, usable: Value) -> Value {
    let mut config = json!({"id": format!("id-{name}"), "name": name, "transport": "stdio", "command": "/BIN", "args": [], "workingDirectory": "",
        "env": [{"key": "PATH", "value": "/usr/bin:/bin"}, {"key": "A", "value": "1"}], "envPassthrough": [], "headers": [], "url": "", "enabled": true});
    config.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    let mut server = json!({"config": config, "command": "/BIN", "args": ["--flag"], "workingDirectory": "", "path": "/usr/bin:/bin", "url": "", "authorization": null, "proxied": false});
    server.as_object_mut().unwrap().extend(usable.as_object().unwrap().clone());
    server
}

#[tokio::test]
async fn mcp_servers_go_with_new_and_resumed_sessions() {
    let servers = [
        usable("alpha", json!({}), json!({})),
        usable("web server", json!({"transport": "http", "command": "", "args": [], "url": "https://x.example/mcp", "headers": [{"key": "X-K", "value": "v"}]}), json!({"command": "", "args": [], "url": "https://x.example/mcp", "path": null})),
        json!({"config": usable("nope", json!({"command": "/nonexistent/cmd"}), json!({}))["config"], "error": "Command not found: /nonexistent/cmd", "reason": "command_not_found"}),
    ];
    let handoff = acp_mcp_servers(&servers, &[], &McpForm::default());
    assert_eq!(handoff.dropped.len(), 1);
    let (mut run, agent) = scenario("mcp", custom_agent_flavor("fake"), FacadeOptions { mcp_servers: handoff.servers, ..options() }).await;
    run.call("initialize", serde_json::from_str(INIT).unwrap()).await;
    run.call("thread/start", json!({"cwd": "/w", "runtimeWorkspaceRoots": ["/w"]})).await;
    run.call("thread/resume", json!({"threadId": "old-1", "cwd": "/w", "runtimeWorkspaceRoots": ["/w"]})).await;
    finish("mcp", run, agent).await;
}

#[tokio::test]
async fn silent_turn_is_ended_by_the_stall_clock() {
    let (mut run, agent) = scenario("stall", custom_agent_flavor("fake"), FacadeOptions { turn_stall: Some(Duration::from_millis(400)), ..options() }).await;
    run.call("initialize", serde_json::from_str(INIT).unwrap()).await;
    let started = run.call("thread/start", json!({"cwd": "/w", "runtimeWorkspaceRoots": ["/w"]})).await;
    let thread = started["result"]["thread"]["id"].as_str().unwrap().to_string();
    run.call("turn/start", json!({"threadId": thread, "input": [{"type": "text", "text": "quiet", "text_elements": []}]})).await;
    run.wait(Run::completed).await;
    finish("stall", run, agent).await;
}

#[tokio::test]
async fn steering_by_prompt_ends_both_prompts_together() {
    let (mut run, agent) = scenario("steer", Flavor::Devin, options()).await;
    run.call("initialize", serde_json::from_str(INIT).unwrap()).await;
    let started = run.call("thread/start", json!({"cwd": "/w", "runtimeWorkspaceRoots": ["/w"]})).await;
    let thread = started["result"]["thread"]["id"].as_str().unwrap().to_string();
    let turn = run.call("turn/start", json!({"threadId": thread, "input": [{"type": "text", "text": "work", "text_elements": []}]})).await;
    let turn = turn["result"]["turn"]["id"].as_str().unwrap().to_string();
    run.wait(|e| e["event"] == "notification" && e["method"] == "item/started").await;
    run.call("turn/steer", json!({"threadId": thread, "expectedTurnId": turn, "input": [{"type": "text", "text": "go left", "text_elements": []}]})).await;
    run.wait(Run::completed).await;
    run.call("turn/steer", json!({"threadId": thread, "expectedTurnId": turn, "input": [{"type": "text", "text": "late", "text_elements": []}]})).await;
    finish("steer", run, agent).await;
}

// ---- settings, sign-in, slash commands, images, the app's own tool bridge, steering extension ----

fn input(text: &str) -> Value {
    json!([{"type": "text", "text": text, "text_elements": []}])
}

fn merge(mut base: Value, extra: Value) -> Value {
    base.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    base
}

async fn start(run: &mut Run, extra: Value) -> String {
    let started = run.call("thread/start", merge(json!({"cwd": "/w", "runtimeWorkspaceRoots": ["/w"]}), extra)).await;
    started["result"]["thread"]["id"].as_str().unwrap_or("").to_string()
}

async fn turn(run: &mut Run, thread: &str, extra: Value, text: &str) -> Value {
    run.call("turn/start", merge(json!({"threadId": thread, "input": input(text)}), extra)).await
}

async fn open_scenario(name: &str, flavor: Flavor, options: FacadeOptions) -> (Run, tokio::task::JoinHandle<()>) {
    let (mut run, agent) = scenario(name, flavor, options).await;
    run.call("initialize", serde_json::from_str(INIT).unwrap()).await;
    (run, agent)
}

#[tokio::test]
async fn config_writes_model_effort_and_session_settings() {
    let (mut run, agent) = open_scenario("settings-config", custom_agent_flavor("fake"), options()).await;
    let thread = start(&mut run, json!({"model": "m-b", "effort": "high"})).await;
    turn(&mut run, &thread, json!({"model": "m-c", "effort": "low", "sessionSettings": {"verbose": true, "style": "terse"}}), "hi").await;
    run.done(1).await;
    turn(&mut run, &thread, json!({"model": "nope"}), "hi").await;
    turn(&mut run, &thread, json!({"sessionSettings": {"verbose": "x"}}), "hi").await;
    run.done(2).await;
    turn(&mut run, &thread, json!({"sessionSettings": {"style": "other"}}), "hi").await;
    run.done(3).await;
    turn(&mut run, &thread, json!({"sessionSettings": {"verbose": 5}}), "hi").await;
    run.call("thread/resume", json!({"threadId": thread, "cwd": "/w", "runtimeWorkspaceRoots": ["/w"], "model": "m-a"})).await;
    turn(&mut run, &thread, json!({"effort": "high"}), "hi").await;
    run.done(4).await;
    finish("settings-config", run, agent).await;
}

#[tokio::test]
async fn model_without_config_option_uses_set_model() {
    let (mut run, agent) = open_scenario("settings-set-model", custom_agent_flavor("fake"), options()).await;
    let thread = start(&mut run, json!({"model": "x/two", "effort": "high"})).await;
    turn(&mut run, &thread, json!({"model": "x/one", "effort": "low"}), "hi").await;
    run.done(1).await;
    turn(&mut run, &thread, json!({"effort": "medium"}), "hi").await;
    run.done(2).await;
    turn(&mut run, &thread, json!({"effort": "high"}), "hi").await;
    run.done(3).await;
    finish("settings-set-model", run, agent).await;
}

#[tokio::test]
async fn model_config_id_flavor_writes_the_model_option() {
    let (mut run, agent) = open_scenario("settings-model-config-id", custom_agent_flavor("kiro-cli"), options()).await;
    let thread = start(&mut run, json!({"model": "m-b"})).await;
    turn(&mut run, &thread, json!({"model": "m-b"}), "hi").await;
    run.done(1).await;
    turn(&mut run, &thread, json!({"model": "m-c"}), "hi").await;
    run.done(2).await;
    finish("settings-model-config-id", run, agent).await;
}

#[tokio::test]
async fn model_config_id_flavor_falls_back_to_set_model() {
    let (mut run, agent) = open_scenario("settings-model-config-missing", custom_agent_flavor("kiro-cli"), options()).await;
    let thread = start(&mut run, json!({"model": "x/two"})).await;
    turn(&mut run, &thread, json!({"model": "x/one"}), "hi").await;
    run.done(1).await;
    finish("settings-model-config-missing", run, agent).await;
}

#[tokio::test]
async fn model_set_that_could_not_be_saved_is_accepted() {
    let (mut run, agent) = open_scenario("settings-set-model-unsaved", Flavor::Kimi, options()).await;
    let thread = start(&mut run, json!({"model": "x/two"})).await;
    turn(&mut run, &thread, json!({"model": "x/one"}), "hi").await;
    run.done(1).await;
    finish("settings-set-model-unsaved", run, agent).await;
}

#[tokio::test]
async fn session_settings_are_read_and_written() {
    let (mut run, agent) = open_scenario("settings-session", custom_agent_flavor("fake"), options()).await;
    let thread = start(&mut run, json!({})).await;
    run.call("codebot/sessionSettings/read", json!({"threadId": thread})).await;
    run.call("codebot/sessionSettings/set", json!({"threadId": thread, "configId": "verbose", "value": true})).await;
    run.call("codebot/sessionSettings/set", json!({"threadId": thread, "configId": "style", "value": "terse"})).await;
    run.call("codebot/sessionSettings/set", json!({"threadId": thread, "configId": "style", "value": "loud"})).await;
    run.call("codebot/sessionSettings/set", json!({"threadId": thread, "configId": "nope", "value": "x"})).await;
    turn(&mut run, &thread, json!({}), "hi").await;
    run.call("codebot/sessionSettings/set", json!({"threadId": thread, "configId": "verbose", "value": false})).await;
    run.call("turn/interrupt", json!({"threadId": thread})).await;
    run.done(1).await;
    finish("settings-session", run, agent).await;
}

fn account() -> Option<Value> {
    Some(json!({"email": "a@b.example", "planType": "pro"}))
}

#[tokio::test]
async fn account_is_read_when_signed_in() {
    let (mut run, agent) = open_scenario("signin-account", custom_agent_flavor("fake"), FacadeOptions { account: account(), ..options() }).await;
    run.call("account/read", json!({"refreshToken": false})).await;
    run.call("account/rateLimits/read", json!({})).await;
    start(&mut run, json!({})).await;
    finish("signin-account", run, agent).await;
}

#[tokio::test]
async fn signed_out_agent_has_no_account_and_cannot_start_threads() {
    let (mut run, agent) = open_scenario("signin-signed-out", custom_agent_flavor("fake"), FacadeOptions { account: account(), ..options() }).await;
    run.call("account/read", json!({"refreshToken": false})).await;
    run.call("account/rateLimits/read", json!({})).await;
    run.call("model/list", json!({"includeHidden": false})).await;
    start(&mut run, json!({})).await;
    finish("signin-signed-out", run, agent).await;
}

#[tokio::test]
async fn no_models_means_signed_out_when_the_flavor_says_so() {
    let options = FacadeOptions { allow_no_models: false, no_models_when_signed_out: true, ..options() };
    let (mut run, agent) = open_scenario("signin-no-models-signed-out", custom_agent_flavor("fake"), options).await;
    run.call("account/read", json!({})).await;
    start(&mut run, json!({})).await;
    finish("signin-no-models-signed-out", run, agent).await;
}

#[tokio::test]
async fn no_models_is_an_error_unless_allowed() {
    let options = FacadeOptions { allow_no_models: false, ..options() };
    let (run, agent) = scenario("signin-no-models-error", custom_agent_flavor("fake"), options).await;
    let mut run = run;
    run.call("initialize", serde_json::from_str(INIT).unwrap()).await;
    finish("signin-no-models-error", run, agent).await;
}

#[tokio::test]
async fn authenticate_is_sent_when_the_agent_lists_the_method() {
    let options = FacadeOptions { authenticate: Some("key".into()), ..options() };
    let (mut run, agent) = open_scenario("signin-authenticate", custom_agent_flavor("fake"), options).await;
    run.call("account/read", json!({})).await;
    start(&mut run, json!({})).await;
    finish("signin-authenticate", run, agent).await;
}

#[tokio::test]
async fn unusable_sign_in_is_retried_once_then_reported() {
    let (run, agent) = scenario("signin-unusable", Flavor::Cursor, options()).await;
    let mut run = run;
    run.call("initialize", serde_json::from_str(INIT).unwrap()).await;
    finish("signin-unusable", run, agent).await;
}

#[tokio::test]
async fn authentication_text_in_a_failure_signs_the_agent_out() {
    let options = FacadeOptions { sign_in_message: "please sign in".into(), ..options() };
    let (mut run, agent) = open_scenario("signin-auth-text", custom_agent_flavor("fake"), options).await;
    run.call("account/read", json!({})).await;
    start(&mut run, json!({})).await;
    finish("signin-auth-text", run, agent).await;
}

#[tokio::test]
async fn slash_commands_are_announced_inside_and_outside_turns() {
    let (mut run, agent) = open_scenario("slash-commands", custom_agent_flavor("fake"), options()).await;
    let thread = start(&mut run, json!({})).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    turn(&mut run, &thread, json!({}), "hi").await;
    run.done(1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    finish("slash-commands", run, agent).await;
}

fn image_path(name: &str) -> String {
    format!("{}/tests/fixtures/img/{name}", env!("CARGO_MANIFEST_DIR"))
}

async fn media(name: &str, options: FacadeOptions) {
    let (mut run, agent) = open_scenario(name, custom_agent_flavor("fake"), options).await;
    let thread = start(&mut run, json!({})).await;
    let image = |file: &str| json!({"type": "localImage", "path": image_path(file)});
    let mention = |file: &str| json!({"type": "mention", "name": file, "path": image_path(file)});
    let items = json!([{"type": "text", "text": "look", "text_elements": []}, image("dot.png"), mention("beep.wav"), mention("note.txt"), image("dot.png"), image("dot.png"), image("dot.png"), {"type": "skill", "name": "x", "path": "/x"}]);
    run.call("turn/start", json!({"threadId": thread, "input": items})).await;
    run.done(1).await;
    finish(name, run, agent).await;
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test]
async fn images_and_attached_files_go_into_the_prompt() {
    media("images", options()).await;
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test]
async fn audio_files_stay_text_when_the_agent_takes_no_audio() {
    media("images-no-audio", options()).await;
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test]
async fn images_beyond_the_media_limit_become_text() {
    media("images-full", FacadeOptions { flavor_overrides: vec![("promptMediaBase64Bytes".into(), json!(200))], ..options() }).await;
}

#[tokio::test]
async fn bridge_tools_are_allowed_without_a_card_and_other_tools_ask() {
    let tools = json!([{"type": "namespace", "name": "codebot", "tools": [{"type": "function", "name": "echo", "inputSchema": {"type": "object"}}]}]);
    let server = json!({"type": "http", "name": "codebot", "url": "http://127.0.0.1:0/mcp", "headers": [{"name": "Authorization", "value": "Bearer <token>"}]});
    let options = FacadeOptions {
        flavor_overrides: vec![("bridgeToolsWithoutCard".into(), json!(true)), ("mcpCallInputNamesServer".into(), json!(true))],
        ..options()
    };
    let (mut run, agent) = open_scenario("bridge", custom_agent_flavor("fake"), options).await;
    let thread = start(&mut run, json!({"dynamicTools": tools, "codebotBridgeServers": [server]})).await;
    turn(&mut run, &thread, json!({}), "named").await;
    run.done(1).await;
    turn(&mut run, &thread, json!({}), "other").await;
    run.answer("item/permissions/requestApproval", json!({"permissions": {"other": true}})).await;
    run.done(2).await;
    turn(&mut run, &thread, json!({}), "server").await;
    run.done(3).await;
    turn(&mut run, &thread, json!({}), "command").await;
    run.answer("item/commandExecution/requestApproval", json!({"decision": "decline"})).await;
    run.done(4).await;
    run.call("thread/resume", json!({"threadId": thread, "cwd": "/w", "runtimeWorkspaceRoots": ["/w"], "dynamicTools": tools})).await;
    finish("bridge", run, agent).await;
}

#[tokio::test]
async fn steering_through_the_agent_extension() {
    let (mut run, agent) = open_scenario("steer-extension", custom_agent_flavor("fake"), options()).await;
    run.call("model/list", json!({"includeHidden": false})).await;
    let thread = start(&mut run, json!({})).await;
    let started = turn(&mut run, &thread, json!({}), "work").await;
    let turn_id = started["result"]["turn"]["id"].as_str().unwrap().to_string();
    run.wait(|e| e["event"] == "notification" && e["method"] == "item/started").await;
    let steer = |id: &str, text: &str| json!({"threadId": thread, "expectedTurnId": id, "clientUserMessageId": "m1", "input": input(text)});
    run.call("turn/steer", steer(&turn_id, "go left")).await;
    run.call("turn/steer", steer("other-turn", "wrong turn")).await;
    run.call("turn/interrupt", json!({"threadId": thread})).await;
    run.done(1).await;
    run.call("turn/steer", steer(&turn_id, "late")).await;
    finish("steer-extension", run, agent).await;
}

#[tokio::test]
async fn lost_sign_in_ends_the_agent_process() {
    let (mut run, agent) = open_scenario("signin-lost", Flavor::Cursor, options()).await;
    let thread = start(&mut run, json!({})).await;
    turn(&mut run, &thread, json!({}), "hi").await;
    run.done(1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    turn(&mut run, &thread, json!({}), "hi").await;
    finish("signin-lost", run, agent).await;
}

fn context_params(stored: u32, texts: &[&str]) -> Value {
    let memories: Vec<Value> = texts.iter().enumerate().map(|(i, text)| json!({"id": format!("m{i}"), "text": text, "origin": "manual"})).collect();
    json!({"memoryContext": {"memories": memories, "storedCount": stored, "limit": 100}})
}

#[tokio::test]
async fn developer_instructions_and_turn_context_are_sent_like_the_ts_client() {
    let (mut run, agent) = open_scenario("instructions", custom_agent_flavor("fake"), options()).await;
    let open = merge(json!({"developerInstructions": "be brief", "turnStyleReminder": true, "savedLogins": true}), context_params(2, &["likes tea", "no coffee"]));
    let thread = start(&mut run, open.clone()).await;
    turn(&mut run, &thread, json!({}), "one").await;
    run.done(1).await;
    turn(&mut run, &thread, json!({}), "two").await;
    run.done(2).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    // The usage drop after turn two is a compaction: everything goes out again.
    turn(&mut run, &thread, json!({}), "three after compaction").await;
    run.done(3).await;
    turn(&mut run, &thread, json!({}), "four fails").await;
    run.done(4).await;
    turn(&mut run, &thread, json!({}), "five after failure").await;
    run.done(5).await;
    turn(&mut run, &thread, json!({}), "/help me").await;
    run.done(6).await;
    turn(&mut run, &thread, json!({}), "seven after command").await;
    run.done(7).await;
    let resume = merge(merge(json!({"threadId": thread, "cwd": "/w", "runtimeWorkspaceRoots": ["/w"]}), open), merge(json!({"developerInstructions": "be long"}), context_params(3, &["likes tea", "no coffee", "new"])));
    run.call("thread/resume", resume).await;
    turn(&mut run, &thread, json!({}), "eight after resume").await;
    run.done(8).await;
    run.call("codebot/releaseThread", json!({"threadId": thread})).await;
    finish("instructions", run, agent).await;
}

#[tokio::test]
async fn instructions_are_refreshed_after_ten_prompts_without_a_context_size() {
    let (mut run, agent) = open_scenario("instructions-refresh", custom_agent_flavor("fake"), options()).await;
    let thread = start(&mut run, json!({"developerInstructions": "stay"})).await;
    for i in 1..=12 {
        turn(&mut run, &thread, json!({}), &format!("p{i}")).await;
        run.done(i).await;
    }
    finish("instructions-refresh", run, agent).await;
}

#[tokio::test]
async fn a_changed_computer_use_closes_the_held_thread_and_opens_it_again() {
    let (mut run, agent) = open_scenario("computer-use-change", custom_agent_flavor("fake"), options()).await;
    let thread = start(&mut run, json!({"developerInstructions": "x"})).await;
    turn(&mut run, &thread, json!({}), "one").await;
    run.done(1).await;
    run.call("thread/resume", json!({"threadId": thread, "cwd": "/w", "runtimeWorkspaceRoots": ["/w"], "computerUse": false, "developerInstructions": "x"})).await;
    turn(&mut run, &thread, json!({}), "two").await;
    run.done(2).await;
    run.call("codebot/releaseThread", json!({"threadId": thread})).await;
    finish("computer-use-change", run, agent).await;
}

#[tokio::test]
async fn finished_turns_are_recorded_before_turn_completed_when_asked() {
    let (mut run, agent) = open_scenario("instructions-refresh", custom_agent_flavor("fake"), FacadeOptions { record_history: true, ..options() }).await;
    let thread = start(&mut run, json!({"developerInstructions": "stay"})).await;
    for i in 1..=3 {
        turn(&mut run, &thread, json!({}), &format!("p{i}")).await;
        run.done(i).await;
    }
    run.drain();
    let order: Vec<&str> = run.seen.iter().filter_map(|e| e["method"].as_str()).filter(|m| matches!(*m, "codebot/historyTurn" | "turn/completed")).collect();
    assert_eq!(order, ["codebot/historyTurn", "turn/completed", "codebot/historyTurn", "turn/completed", "codebot/historyTurn", "turn/completed"]);
    let records: Vec<&Value> = run.seen.iter().filter(|e| e["method"] == "codebot/historyTurn").map(|e| &e["params"]).collect();
    assert_eq!(records[0]["status"], "completed");
    assert_eq!(records[0]["items"][0]["text"], "ok");
    assert!(records[1]["startedAt"].as_f64().unwrap() > records[0]["startedAt"].as_f64().unwrap());
    drop(agent);
}

#[tokio::test]
async fn history_fragments_are_served_for_the_app_store() {
    let (mut run, agent) = scenario("history", custom_agent_flavor("fake"), options()).await;
    run.call("initialize", serde_json::from_str(INIT).unwrap()).await;
    let ask = json!({"threadId": "old-1", "cwd": "/w", "items": "full", "codebotBridgeServers": history_bridge()});
    let answer = run.call("codebot/historyFragments", ask).await;
    assert_eq!(answer["result"]["opened"], true);
    let fragments = answer["result"]["fragments"].as_array().unwrap();
    assert!(!fragments.is_empty());
    assert_eq!(answer["result"]["hasUpdates"], true);
    assert!(fragments.iter().all(|f| f["turnId"].as_str().unwrap().starts_with("old-1:history:")));
    finish_without_results(run, agent).await;
}

async fn finish_without_results(mut run: Run, agent: tokio::task::JoinHandle<()>) {
    tokio::time::sleep(Duration::from_millis(100)).await;
    run.drain();
    agent.await.expect("the recorded exchange did not complete");
}

// ---- usage text, attachments that cannot be read, idle release ----

async fn usage(name: &str, prompts: &[&str]) {
    let (mut run, agent) = open_scenario(name, custom_agent_flavor("fake"), options()).await;
    for prompt in prompts {
        run.call("codebot/usageText", json!({"prompt": prompt})).await;
    }
    finish(name, run, agent).await;
}

#[tokio::test]
async fn usage_text_is_read_in_a_private_session_and_trimmed() {
    usage("usage-text", &["/usage", "/usage", "/usage", "/usage again"]).await;
}

#[tokio::test]
async fn usage_text_of_a_signed_out_agent_is_null() {
    usage("usage-text-signed-out", &["/usage"]).await;
}

#[cfg(unix)]
#[tokio::test]
async fn unreadable_attachments_fail_with_the_texts_of_node() {
    use std::os::unix::fs::PermissionsExt;
    let (mut run, agent) = open_scenario("attachment-errors", custom_agent_flavor("fake"), options()).await;
    let dir = std::env::temp_dir().join(format!("acp-attach-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let at = |name: &str| dir.join(name).to_string_lossy().to_string();
    for name in ["locked.png", "locked.wav", "plain.txt"] {
        std::fs::write(at(name), "x").unwrap();
    }
    for name in ["locked.png", "locked.wav"] {
        std::fs::set_permissions(at(name), std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    std::fs::create_dir(at("folder.png")).unwrap();
    std::fs::create_dir(at("folder.wav")).unwrap();
    let thread = start(&mut run, json!({})).await;
    let items = [
        json!({"type": "localImage", "path": at("missing.png")}),
        json!({"type": "localImage", "path": at("folder.png")}),
        json!({"type": "localImage", "path": at("locked.png")}),
        json!({"type": "localImage", "path": format!("{}/inside.png", at("plain.txt"))}),
        json!({"type": "mention", "name": "m", "path": at("missing.wav")}),
        json!({"type": "mention", "name": "m", "path": at("locked.wav")}),
        json!({"type": "mention", "name": "m", "path": at("folder.wav")}),
    ];
    for item in items {
        run.call("turn/start", json!({"threadId": thread, "input": [{"type": "text", "text": "x", "text_elements": []}, item]})).await;
    }
    // The agent is root-free here; the files are only opened by the facade.
    for name in ["locked.png", "locked.wav"] {
        let _ = std::fs::set_permissions(at(name), std::fs::Permissions::from_mode(0o600));
    }
    let shown = dir.to_string_lossy().to_string();
    run.results = run.results.into_iter().map(|r| serde_json::from_str(&r.to_string().replace(&shown, "/w")).unwrap()).collect();
    let _ = std::fs::remove_dir_all(&dir);
    finish("attachment-errors", run, agent).await;
}

fn idle_options(extra: Vec<(String, Value)>) -> FacadeOptions {
    FacadeOptions { idle_release: Duration::from_millis(400), flavor_overrides: extra, ..options() }
}

#[tokio::test]
async fn an_idle_thread_is_released_after_the_timeout_and_opened_again_on_use() {
    let (mut run, agent) = open_scenario("idle-release", custom_agent_flavor("fake"), idle_options(Vec::new())).await;
    let thread = start(&mut run, json!({"developerInstructions": "be brief"})).await;
    turn(&mut run, &thread, json!({}), "one").await;
    run.done(1).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    run.call("turn/interrupt", json!({"threadId": thread})).await;
    run.call("codebot/sessionSettings/read", json!({"threadId": thread})).await;
    turn(&mut run, &thread, json!({}), "two after release").await;
    run.done(2).await;
    run.call("codebot/releaseIdle", json!({})).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    turn(&mut run, &thread, json!({}), "three after forced release").await;
    run.done(3).await;
    run.call("codebot/releaseThread", json!({"threadId": thread})).await;
    finish("idle-release", run, agent).await;
}

#[tokio::test]
async fn the_older_idle_thread_is_released_when_another_turns_idle() {
    let (mut run, agent) = open_scenario("idle-limit", custom_agent_flavor("fake"), options()).await;
    let first = start(&mut run, json!({})).await;
    let second = start(&mut run, json!({})).await;
    turn(&mut run, &first, json!({}), "a1").await;
    run.done(1).await;
    turn(&mut run, &second, json!({}), "b1").await;
    run.done(2).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    turn(&mut run, &first, json!({}), "a2 wakes the first").await;
    run.done(3).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    run.call("codebot/releaseThread", json!({"threadId": first})).await;
    run.call("codebot/releaseThread", json!({"threadId": second})).await;
    finish("idle-limit", run, agent).await;
}

#[tokio::test]
async fn a_restart_notice_flavor_tells_the_model_about_the_idle_stop_once() {
    let options = idle_options(vec![("restartNoticeOnReload".into(), json!(true))]);
    let (mut run, agent) = open_scenario("idle-reload-note", custom_agent_flavor("fake"), options).await;
    let thread = start(&mut run, json!({})).await;
    turn(&mut run, &thread, json!({}), "one").await;
    run.done(1).await;
    run.call("codebot/releaseIdle", json!({})).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    turn(&mut run, &thread, json!({}), "/help after release").await;
    run.done(2).await;
    turn(&mut run, &thread, json!({}), "three keeps the note for the first prompt").await;
    run.done(3).await;
    turn(&mut run, &thread, json!({}), "four").await;
    run.done(4).await;
    run.call("codebot/releaseThread", json!({"threadId": thread})).await;
    finish("idle-reload-note", run, agent).await;
}

async fn kimi_turns(name: &str, texts: &[&str]) {
    let (mut run, agent) = open_scenario(name, Flavor::Kimi, options()).await;
    let thread = start(&mut run, json!({})).await;
    for (index, text) in texts.iter().enumerate() {
        turn(&mut run, &thread, json!({}), text).await;
        run.done(index + 1).await;
    }
    finish(name, run, agent).await;
}

#[tokio::test]
async fn kimi_subagent_cards_match_ts() {
    kimi_turns("kimi-subagents", &["delegate", "fail", "open", "background", "content", "ended", "text"]).await;
}

#[tokio::test]
async fn kimi_subagent_cards_are_clamped_like_ts() {
    kimi_turns("kimi-subagents-many", &["many"]).await;
}

#[tokio::test]
async fn kimi_subagents_stop_when_the_thread_is_released() {
    let name = "kimi-subagent-release";
    let (mut run, agent) = open_scenario(name, Flavor::Kimi, options()).await;
    let thread = start(&mut run, json!({})).await;
    turn(&mut run, &thread, json!({}), "hold").await;
    let updates = |seen: &[Value]| seen.iter().filter(|e| e["method"] == "turn/subagents/updated").count();
    run.until(|seen| updates(seen) >= 1).await;
    run.call("codebot/releaseThread", json!({"threadId": thread})).await;
    run.until(|seen| updates(seen) >= 2).await;
    run.facade.stop().await;
    finish(name, run, agent).await;
}

#[tokio::test]
async fn kimi_subagents_and_the_turn_end_when_the_client_stops() {
    let name = "kimi-subagent-stop";
    let (mut run, agent) = open_scenario(name, Flavor::Kimi, options()).await;
    let thread = start(&mut run, json!({})).await;
    turn(&mut run, &thread, json!({}), "hold").await;
    run.until(|seen| seen.iter().any(|e| e["method"] == "turn/subagents/updated")).await;
    run.facade.stop().await;
    finish(name, run, agent).await;
}

// ----- Kimi account readers in the facade: the saved sign-in check of the Python CLI and the rate limits -----

const KIMI_API: &str = "https://api.kimi.com/coding/v1";
const KIMI_LATER: i64 = 4_102_444_800;
const KIMI_PAST: i64 = 1_000_000_000;

/// One scripted answer: the status and the JSON body (none: not JSON).
type KimiReply = (u16, Option<Value>);

/// The scripted `fetch` of the recorder: replies per URL in order (the last one stays), "fetch failed" for others.
#[derive(Default)]
struct KimiStub {
    replies: std::sync::Mutex<std::collections::HashMap<String, std::collections::VecDeque<KimiReply>>>,
    fetches: std::sync::Mutex<Vec<Value>>,
}

impl KimiStub {
    fn new(replies: &[(&str, &[KimiReply])]) -> std::sync::Arc<KimiStub> {
        let stub = KimiStub::default();
        for (path, list) in replies {
            stub.replies.lock().unwrap().insert(format!("{KIMI_API}{path}"), list.iter().cloned().collect());
        }
        std::sync::Arc::new(stub)
    }

    fn result(&self) -> Value {
        json!({"method": "kimi/fetches", "ok": true, "result": self.fetches.lock().unwrap().clone()})
    }
}

impl codebot_providers::kimi::KimiHttp for KimiStub {
    fn get(&self, url: &str, bearer: &str, _timeout: Duration, _read_body: fn(u16) -> bool) -> Result<codebot_providers::kimi::HttpReply, String> {
        self.fetches.lock().unwrap().push(json!({"url": url, "authorization": format!("Bearer {bearer}")}));
        let mut replies = self.replies.lock().unwrap();
        let Some(list) = replies.get_mut(url).filter(|list| !list.is_empty()) else {
            return Err(codebot_providers::kimi::FETCH_FAILED.into());
        };
        let (status, body) = if list.len() > 1 { list.pop_front().unwrap() } else { list[0].clone() };
        Ok(codebot_providers::kimi::HttpReply { status, body: Ok(body.map(|body| body.to_string().into_bytes()).unwrap_or_default()) })
    }
}

/// A Kimi share folder (`KIMI_SHARE_DIR`) with the managed sign-in of the recorder.
struct KimiShare(std::path::PathBuf);

impl KimiShare {
    fn new(expires_at: i64) -> KimiShare {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let at = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("kimi-share-{}-{at}", std::process::id()));
        std::fs::create_dir_all(dir.join("credentials")).unwrap();
        std::fs::write(
            dir.join("config.toml"),
            "default_model = \"kimi-code/kimi-for-coding\"\n\n[providers.\"managed:kimi-code\"]\ntype = \"kimi\"\n\n[providers.\"managed:kimi-code\".oauth]\nstorage = \"file\"\nkey = \"oauth/kimi-code\"\n",
        )
        .unwrap();
        let token = json!({"access_token": "tok-a", "refresh_token": "ref-a", "expires_at": expires_at});
        std::fs::write(dir.join("credentials").join("kimi-code.json"), token.to_string()).unwrap();
        KimiShare(dir)
    }

    fn options(&self, http: &std::sync::Arc<KimiStub>) -> FacadeOptions {
        let env = [("KIMI_SHARE_DIR".to_string(), self.0.display().to_string())].into_iter().collect();
        let mut kimi = codebot_providers::kimi::KimiAccount::new(true, true, env);
        kimi.http = http.clone();
        FacadeOptions { kimi: Some(kimi), ..options() }
    }
}

impl Drop for KimiShare {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn kimi_usage_body() -> Value {
    json!({
        "usage": {"limit": "100", "used": "25", "remaining": "75", "resetTime": "2026-12-17T00:00:00Z"},
        "limits": [{"window": {"duration": 300, "timeUnit": "TIME_UNIT_MINUTE"}, "detail": {"limit": "50", "remaining": "10", "resetTime": "2026-12-10T15:00:00Z"}}],
    })
}

async fn kimi_finish(name: &str, mut run: Run, agent: tokio::task::JoinHandle<()>, http: &KimiStub) {
    run.results.push(http.result());
    finish(name, run, agent).await;
}

#[tokio::test]
async fn kimi_refused_sign_in_with_an_expired_token_fails_only_the_turn() {
    let name = "kimi-signin-turn";
    let share = KimiShare::new(KIMI_PAST);
    let http = KimiStub::new(&[("/models", &[(401, None)])]);
    let (mut run, agent) = open_scenario(name, Flavor::Kimi, share.options(&http)).await;
    let thread = start(&mut run, json!({})).await;
    turn(&mut run, &thread, json!({}), "empty").await;
    run.done(1).await;
    run.call("account/rateLimits/read", json!({})).await;
    turn(&mut run, &thread, json!({}), "hi").await;
    run.done(2).await;
    kimi_finish(name, run, agent, &http).await;
}

#[tokio::test]
async fn kimi_refused_sign_in_ends_the_agent_and_is_refused_again_at_the_next_start() {
    let share = KimiShare::new(KIMI_LATER);
    let name = "kimi-signin-lasting";
    let http = KimiStub::new(&[("/models", &[(401, None)]), ("/usages", &[(200, Some(kimi_usage_body()))])]);
    let (mut run, agent) = open_scenario(name, Flavor::Kimi, share.options(&http)).await;
    let thread = start(&mut run, json!({})).await;
    run.call("account/rateLimits/read", json!({})).await;
    turn(&mut run, &thread, json!({}), "empty").await;
    run.done(1).await;
    run.wait(|e| e["event"] == "exit").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    run.call("account/rateLimits/read", json!({})).await;
    kimi_finish(name, run, agent, &http).await;

    let name = "kimi-signin-at-start";
    let http = KimiStub::new(&[]);
    let (mut run, agent) = open_scenario(name, Flavor::Kimi, share.options(&http)).await;
    run.call("account/read", json!({"refreshToken": false})).await;
    run.call("model/list", json!({"includeHidden": false})).await;
    run.call("account/rateLimits/read", json!({})).await;
    start(&mut run, json!({})).await;
    kimi_finish(name, run, agent, &http).await;
}

#[tokio::test]
async fn kimi_kept_sign_in_gives_the_empty_answer_failure_and_usage_errors_pass_through() {
    let name = "kimi-signin-kept";
    let share = KimiShare::new(KIMI_LATER);
    let http = KimiStub::new(&[("/models", &[(200, Some(json!({"data": []})))]), ("/usages", &[(500, None), (200, Some(kimi_usage_body()))])]);
    let (mut run, agent) = open_scenario(name, Flavor::Kimi, share.options(&http)).await;
    let thread = start(&mut run, json!({})).await;
    turn(&mut run, &thread, json!({}), "empty").await;
    run.done(1).await;
    run.call("account/rateLimits/read", json!({})).await;
    run.call("account/rateLimits/read", json!({})).await;
    kimi_finish(name, run, agent, &http).await;
}

#[tokio::test]
async fn kimi_sign_in_is_not_checked_for_a_model_outside_kimi_code() {
    let name = "kimi-signin-other-model";
    let share = KimiShare::new(KIMI_LATER);
    let http = KimiStub::new(&[("/models", &[(401, None)])]);
    let (mut run, agent) = open_scenario(name, Flavor::Kimi, share.options(&http)).await;
    let thread = start(&mut run, json!({})).await;
    turn(&mut run, &thread, json!({}), "empty").await;
    run.done(1).await;
    kimi_finish(name, run, agent, &http).await;
}

#[tokio::test]
async fn kimi_profile_client_cancels_permission_requests() {
    let name = "kimi-profile-permission";
    let http = KimiStub::new(&[]);
    let (mut run, agent) = open_scenario(name, Flavor::Kimi, FacadeOptions { profile_generation: true, ..options() }).await;
    let thread = start(&mut run, json!({})).await;
    turn(&mut run, &thread, json!({}), "ask").await;
    run.done(1).await;
    kimi_finish(name, run, agent, &http).await;
}


// ---- OpenCode account readers on the facade (`OpenCodeAccount`): the scenarios of `opencode-session.cases.json`,
// recorded with the TS driver's closures (`savedKey`, `providerKeyStored`, `providerRefusalStatus`,
// `savedKeyShadowed`, `readRateLimits`) over the same OpenCode data folder ----

/// The scripted `fetch` of the OpenCode recorder: the Go usage replies in order (the last one stays).
#[derive(Default)]
struct GoUsageStub {
    replies: std::sync::Mutex<std::collections::VecDeque<KimiReply>>,
    fetches: std::sync::Mutex<Vec<Value>>,
}

impl codebot_providers::opencode_usage::GoUsageHttp for GoUsageStub {
    fn get(&self, url: &str, bearer: &str, _timeout: Duration) -> Result<codebot_providers::kimi::HttpReply, String> {
        self.fetches.lock().unwrap().push(json!({"url": url, "authorization": format!("Bearer {bearer}")}));
        let mut list = self.replies.lock().unwrap();
        if url != codebot_providers::opencode_usage::OPENCODE_GO_USAGE_URL || list.is_empty() {
            return Err(codebot_providers::kimi::FETCH_FAILED.into());
        }
        let (status, body) = if list.len() > 1 { list.pop_front().unwrap() } else { list[0].clone() };
        let body = if (200..300).contains(&status) { body.map(|body| body.to_string().into_bytes()).unwrap_or_default() } else { Vec::new() };
        Ok(codebot_providers::kimi::HttpReply { status, body: Ok(body) })
    }
}

/// An OpenCode data folder (`XDG_DATA_HOME`) with the recorder's `opencode.db`.
struct OpenCodeData(std::path::PathBuf);

impl OpenCodeData {
    fn new(data: &Value) -> OpenCodeData {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let at = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("opencode-data-{}-{at}", std::process::id()));
        let folder = root.join("opencode");
        std::fs::create_dir_all(&folder).unwrap();
        let database = rusqlite::Connection::open(folder.join("opencode.db")).unwrap();
        database
            .execute_batch(
                "CREATE TABLE credential (id TEXT PRIMARY KEY, integration_id TEXT, value TEXT, active INTEGER, time_created INTEGER);
                 CREATE TABLE session_message (session_id TEXT, seq INTEGER, data);",
            )
            .unwrap();
        for row in data["credentials"].as_array().unwrap() {
            database
                .execute(
                    "INSERT INTO credential VALUES (?, ?, ?, ?, ?)",
                    rusqlite::params![row[0].as_str(), row[1].as_str(), row[2].as_str(), row[3].as_i64(), row[4].as_i64()],
                )
                .unwrap();
        }
        for row in data["messages"].as_array().unwrap() {
            database
                .execute("INSERT INTO session_message VALUES (?, ?, ?)", rusqlite::params![row[0].as_str(), row[1].as_i64(), row[2].as_str()])
                .unwrap();
        }
        OpenCodeData(root)
    }
}

impl Drop for OpenCodeData {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn opencode_key_checks_and_go_usage_match_the_ts_driver() {
    let cases: Value = serde_json::from_str(include_str!("fixtures/opencode-session.cases.json")).unwrap();
    assert_eq!(cases.as_object().unwrap().len(), 4);
    for (name, case) in cases.as_object().unwrap() {
        let data = OpenCodeData::new(&case["data"]);
        let stub = std::sync::Arc::new(GoUsageStub::default());
        for reply in case["replies"].as_array().unwrap() {
            let status = reply["status"].as_u64().unwrap() as u16;
            stub.replies.lock().unwrap().push_back((status, reply.get("body").cloned()));
        }
        let env = [("XDG_DATA_HOME".to_string(), data.0.display().to_string())].into_iter().collect();
        let account = codebot_providers::opencode_usage::OpenCodeAccount::new(env, case["apiKey"].as_str().map(str::to_string))
            .with_http(stub.clone());
        let options = FacadeOptions { opencode: Some(account), provider: "opencode".into(), ..options() };
        let (mut run, agent) = open_scenario(name, Flavor::OpenCode, options).await;
        let thread = start(&mut run, json!({})).await;
        run.call("account/rateLimits/read", json!({})).await;
        turn(&mut run, &thread, json!({}), "fail").await;
        run.done(1).await;
        turn(&mut run, &thread, json!({}), "hi").await;
        run.done(2).await;
        run.call("account/rateLimits/read", json!({})).await;
        run.results.push(json!({"method": "opencode/fetches", "ok": true, "result": stub.fetches.lock().unwrap().clone()}));
        finish(name, run, agent).await;
    }
}

#[tokio::test]
async fn opencode_child_session_updates_make_subagent_cards_like_ts() {
    let name = "opencode-child-sessions";
    let (mut run, agent) = open_scenario(name, Flavor::OpenCode, options()).await;
    let thread = start(&mut run, json!({})).await;
    for (index, text) in ["delegate", "failing"].iter().enumerate() {
        turn(&mut run, &thread, json!({}), text).await;
        run.done(index + 1).await;
    }
    finish(name, run, agent).await;
}
