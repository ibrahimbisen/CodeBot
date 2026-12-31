//! Replays `tests/fixtures/attention-host.json` (recorded from the Electron app by `tools/record-attention-host.ts`)
//! against the attention part of the agent host: the payload decoders of the six channels, then scripted flows over the
//! host's registry steps, with the same results, errors (message and reference), agent events in order, client answers
//! and tool approval decisions. The races: an approval answered while its turn stops, a prompt that times out, a
//! takeover that is cancelled.
//!
//! Not compared: the chat changes (`emitConversation`; the registry's chat edits are replayed in the runtime's own
//! fixtures) and the runtime snapshot events (AGENT-PROV's part).
use codebot_agent_host::attention;
use codebot_agent_host::conversation::ThreadIdentity;
use codebot_agent_host::error::AgentError;
use codebot_agent_host::ports::SharedClient;
use codebot_agent_host::request::scoped_payload;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_app_services::agents::AgentService;
use codebot_app_services::browser::{AgentBrowser, AgentSecretPrepared};
use codebot_db::endpoints::MainDb;
use codebot_runtime::agent_client::{
    AgentClient, Capabilities, ClientError, ClientEvent, RequestId, RpcError, ServerRequest,
};
use codebot_runtime::attention_approvals::AwaitOptions;
use codebot_runtime::conversation_runtime::AgentThreadInfo;
use codebot_runtime::tools::net::browser::router::BrowserAttention;
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

fn fixture() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/attention-host.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("read the fixture")).expect("parse the fixture")
}

fn text(value: &Value) -> String {
    serde_json::to_string(value).unwrap()
}

fn error_json(error: &AgentError) -> Value {
    json!({ "message": error.message, "reference": error.reference })
}

#[test]
fn the_decoders_give_the_electron_values_and_errors() {
    let fixture = fixture();
    let cases = fixture["decoders"].as_array().unwrap();
    assert!(cases.len() > 60);
    for case in cases {
        let input = &case["input"];
        let decoded: Result<Value, AgentError> = match case["decoder"].as_str().unwrap() {
            "scope" => scoped_payload(input).map(|payload| json!({ "serverId": input["serverId"], "payload": payload })),
            "prompt" => attention::parse_prompt_response(input)
                .map(|parsed| json!({ "requestId": parsed.request_id, "answers": parsed.answers })),
            "approval" => attention::parse_approval_response(input)
                .map(|parsed| json!({ "requestId": parsed.request_id, "decision": parsed.decision })),
            "readPending" => attention::parse_read_pending_approval(input)
                .map(|parsed| json!({ "agentId": parsed.agent_id, "requestId": parsed.request_id })),
            "takeover" => attention::parse_browser_takeover_response(input)
                .map(|parsed| json!({ "requestId": parsed.request_id, "decision": parsed.decision })),
            "secret" => attention::parse_local_browser_secret_response(input).map(|parsed| {
                let mut value = json!({ "requestId": parsed.request_id, "agentId": parsed.agent_id, "decision": parsed.decision });
                if parsed.decision == "submit" {
                    value["secret"] = json!(parsed.secret);
                }
                if parsed.save_to_vault {
                    value["saveToVault"] = json!(true);
                }
                value
            }),
            other => panic!("decoder {other}"),
        };
        match (case.get("ok"), decoded) {
            (Some(expected), Ok(value)) => {
                // The scoped envelope keeps `undefined` out of the JSON (a missing payload is no key).
                let value = if case["decoder"] == "scope" && value["payload"].is_null() && expected.get("payload").is_none() {
                    json!({ "serverId": value["serverId"] })
                } else {
                    value
                };
                assert_eq!(text(&value), text(expected), "{case}");
            }
            (None, Err(error)) => assert_eq!(error.message, case["error"].as_str().unwrap(), "{case}"),
            (expected, got) => panic!("{case}: expected {expected:?}, got {got:?}"),
        }
    }
}

/// The client answers of a scenario.
#[derive(Default)]
struct World {
    responds: Vec<Value>,
    running: bool,
}

struct FakeClient {
    label: &'static str,
    capabilities: Capabilities,
    world: Arc<Mutex<World>>,
}

impl AgentClient for FakeClient {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }
    fn running(&self) -> bool {
        self.world.lock().unwrap().running
    }
    fn start(&mut self) {}
    fn stop(&mut self) -> Result<(), ClientError> {
        Ok(())
    }
    fn request(&mut self, _method: &str, _params: Value, _timeout_ms: Option<u64>) -> Result<Value, ClientError> {
        Ok(Value::Null)
    }
    fn notify(&mut self, _method: &str, _params: Option<Value>) {}
    fn respond(&mut self, id: &RequestId, result: Value) {
        let request_id = attention::request_id_json(id);
        self.world.lock().unwrap().responds.push(json!({ "client": self.label, "requestId": request_id, "reply": result }));
    }
    fn respond_error(&mut self, _id: &RequestId, _error: RpcError) {}
    fn next_event(&mut self) -> Option<ClientEvent> {
        None
    }
}

/// a1 owns pub-t1, a2 owns pub-t2.
struct Identity;

impl ThreadIdentity for Identity {
    fn agent_thread(&self, agent_id: &str) -> Option<AgentThreadInfo> {
        let thread = match agent_id {
            "a1" => "pub-t1",
            "a2" => "pub-t2",
            _ => return None,
        };
        Some(AgentThreadInfo { thread_id: Some(thread.into()), updated_at: "2025-12-06T00:00:00.000Z".into() })
    }
    fn owns_thread(&self, thread_id: &str) -> bool {
        thread_id == "pub-t1" || thread_id == "pub-t2"
    }
    fn ensure_thread_id_now(&self, agent_id: &str) -> Result<String, String> {
        self.agent_thread(agent_id).and_then(|info| info.thread_id).ok_or_else(|| "unknown agent".into())
    }
    fn restore_thread_identity(&self, _agent_id: &str, _thread_id: Option<&str>, _updated_at: &str) -> Result<(), String> {
        Ok(())
    }
}

fn server_request(value: &Value) -> ServerRequest {
    ServerRequest {
        method: value["method"].as_str().unwrap_or_default().to_string(),
        id: match &value["id"] {
            Value::Number(number) => RequestId::Num(number.as_i64().unwrap()),
            other => RequestId::Str(other.as_str().unwrap().to_string()),
        },
        params: value["params"].clone(),
        detach_after_ms: value["detachAfterMs"].as_u64(),
        subagent: value["subagent"] == true,
        answer_before_ms: value["answerBeforeMs"].as_u64(),
    }
}

fn request_id(value: &Value) -> RequestId {
    match value {
        Value::Number(number) => RequestId::Num(number.as_i64().unwrap()),
        other => RequestId::Str(other.as_str().unwrap().to_string()),
    }
}

type Waiting = (String, Pin<Box<dyn Future<Output = Value>>>);

/// Polls each waiting call once (no runtime: the decisions and takeover results come from the registry steps).
fn poll_waiting(waiting: &mut Vec<Waiting>) -> Vec<Value> {
    let mut context = Context::from_waker(Waker::noop());
    let mut settled = Vec::new();
    waiting.retain_mut(|(label, future)| match future.as_mut().poll(&mut context) {
        Poll::Ready(value) => {
            settled.push(json!({ "label": label, "value": value }));
            false
        }
        Poll::Pending => true,
    });
    settled
}

fn settled_of(step: &Value) -> Vec<Value> {
    step["settled"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let value = entry.get("decision").or_else(|| entry.get("value")).cloned().unwrap_or(Value::Null);
            json!({ "label": entry["label"], "value": value })
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_scripted_flows_match_electron() {
    let fixture = fixture();
    let start = fixture["start"].as_f64().unwrap();
    for scenario in fixture["scenarios"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let services = AppServices::not_ready();
        let host = AgentHost::new(AgentHostConfig {
            user_data: folder.path().to_path_buf(),
            home: folder.path().to_path_buf(),
            app_version: "0.0.0".into(),
            db: Arc::new(MainDb::new(None)),
            services: services.clone(),
        });
        host.conversation().set_identity(Arc::new(Identity));
        host.conversation()
            .with(&host, |runtime| {
                runtime.registry.bind_thread("t1", "a1", Some("pub-t1"));
                runtime.registry.bind_thread("t2", "a2", Some("pub-t2"));
            })
            .unwrap();
        host.attention().use_manual_clock(start);
        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let sink = events.clone();
        let _subscription = services.agent_events().subscribe(move |name, args| {
            if name != "event" {
                return;
            }
            let event = args[0].clone();
            let kind = event["type"].as_str().unwrap_or_default();
            if !kind.starts_with("conversation") && kind != "runtime-snapshot" {
                sink.lock().unwrap().push(event);
            }
        });
        let world = Arc::new(Mutex::new(World { running: true, ..World::default() }));
        let client = |label: &'static str, provider: &str| -> SharedClient {
            let capabilities = Capabilities { provider: provider.into(), ..Capabilities::default() };
            Arc::new(Mutex::new(Box::new(FakeClient { label, capabilities, world: world.clone() })))
        };
        let c1 = client("c1", "codex");
        let c2 = client("c2", "claude");
        assert_eq!(attention::client_id(&host, &c1), "c1");
        assert_eq!(attention::client_id(&host, &c2), "c2");
        let client_of = |label: &str| if label == "c1" { c1.clone() } else { c2.clone() };
        let mut now = start;
        let mut waiting: Vec<Waiting> = Vec::new();

        for step in scenario["steps"].as_array().unwrap() {
            events.lock().unwrap().clear();
            world.lock().unwrap().responds.clear();
            let op = step["op"].as_str().unwrap();
            let outcome: Value = match op {
                "surfaceApproval" | "surfacePrompt" | "surfaceDynamicPrompt" => {
                    let client = client_of(step["client"].as_str().unwrap());
                    let request = server_request(&step["request"]);
                    let done = match op {
                        "surfaceApproval" => {
                            attention::surface_approval(&host, &client, &request, step["kind"].as_str().unwrap())
                        }
                        "surfacePrompt" => attention::surface_prompt(&host, &client, &request),
                        _ => attention::surface_dynamic_prompt(&host, &client, &request),
                    };
                    match done {
                        Ok(()) => json!({ "result": null }),
                        Err(thrown) => json!({ "thrown": thrown }),
                    }
                }
                "surfaceBrowserTakeover" => {
                    let browser = attention::browser(&host);
                    let client = attention::client_id(&host, &client_of(step["client"].as_str().unwrap()));
                    let request = step["request"].clone();
                    waiting.push((
                        step["label"].as_str().unwrap().to_string(),
                        Box::pin(async move { browser.surface_browser_takeover(&client, &request).await }),
                    ));
                    json!({ "result": null })
                }
                "awaitToolApproval" => {
                    let (host, client) = (host.clone(), client_of(step["client"].as_str().unwrap()));
                    let (request, approval) = (step["request"].clone(), step["approval"].clone());
                    let aborted = step["aborted"] == true;
                    let options = AwaitOptions { owner_only: step["ownerOnly"] == true, ..AwaitOptions::default() };
                    waiting.push((
                        step["label"].as_str().unwrap().to_string(),
                        Box::pin(async move {
                            match attention::await_tool_answer(&host, &client, &request, aborted, &approval, options).await {
                                Ok(decision) => json!(decision.decision),
                                Err(error) => json!(error.message),
                            }
                        }),
                    ));
                    json!({ "result": null })
                }
                "respondToApproval" => {
                    let parsed = attention::parse_approval_response(&step["payload"]).unwrap();
                    match attention::respond_to_approval(&host, &parsed) {
                        Ok(()) => json!({ "result": null }),
                        Err(error) => json!({ "error": error_json(&error) }),
                    }
                }
                "respondToPrompt" => {
                    let parsed = attention::parse_prompt_response(&step["payload"]).unwrap();
                    match attention::respond_to_prompt(&host, &parsed).await {
                        Ok(()) => json!({ "result": null }),
                        Err(error) => json!({ "error": error_json(&error) }),
                    }
                }
                "respondToBrowserTakeover" => {
                    let parsed = attention::parse_browser_takeover_response(&step["payload"]).unwrap();
                    match attention::respond_to_browser_takeover(&host, &parsed, false) {
                        Ok(()) => json!({ "result": null }),
                        Err(error) => json!({ "error": error_json(&error) }),
                    }
                }
                "respondToBrowserSecret" => {
                    let parsed = attention::parse_local_browser_secret_response(&step["payload"]).unwrap();
                    match attention::respond_to_browser_secret(&host, &parsed).await {
                        Ok(()) => json!({ "result": null }),
                        Err(error) => json!({ "error": error_json(&error) }),
                    }
                }
                "readPendingApproval" => {
                    let parsed = attention::parse_read_pending_approval(&step["payload"]).unwrap();
                    json!({ "result": attention::read_pending_approval(&host, &parsed).unwrap() })
                }
                "listPendingPrompts" => json!({ "result": attention::list_pending_prompts(&host).unwrap() }),
                "clearForTurn" => {
                    let (thread, turn) = (step["threadId"].as_str().unwrap(), step["turnId"].as_str().unwrap());
                    let completed = step["completed"] == true;
                    attention::step(&host, |registry, ports| registry.clear_for_turn(ports, thread, turn, completed))
                        .unwrap();
                    json!({ "result": null })
                }
                "cancelRequest" => {
                    let client = client_of(step["client"].as_str().unwrap());
                    attention::cancel_request(&host, &client, &request_id(&step["requestId"]), step["stopped"] == true)
                        .unwrap();
                    json!({ "result": null })
                }
                "hasAttention" => {
                    let (agent, thread, turn) = (
                        step["agentId"].as_str().unwrap(),
                        step["threadId"].as_str().unwrap(),
                        step["turnId"].as_str().unwrap(),
                    );
                    let (for_agent, for_turn) = attention::step(&host, |registry, _| {
                        (registry.has_attention_for(agent), registry.has_attention_for_turn(thread, turn))
                    })
                    .unwrap();
                    json!({ "result": { "hasAttentionFor": for_agent, "hasAttentionForTurn": for_turn } })
                }
                "running" => {
                    world.lock().unwrap().running = step["value"] == true;
                    json!({ "result": null })
                }
                "advance" => {
                    now += step["ms"].as_f64().unwrap();
                    host.attention().set_now(now);
                    attention::tick(&host).unwrap();
                    json!({ "result": null })
                }
                other => panic!("op {other}"),
            };
            let settled = poll_waiting(&mut waiting);
            let label = format!("{name}: {step}");
            for key in ["result", "error", "thrown"] {
                assert_eq!(outcome.get(key).map(text), step.get(key).map(text), "{key} of {label}");
            }
            let got_events = events.lock().unwrap().clone();
            let expected_events: Vec<Value> = step["events"].as_array().unwrap().clone();
            assert_eq!(text(&json!(got_events)), text(&json!(expected_events)), "events of {label}");
            let responds = world.lock().unwrap().responds.clone();
            assert_eq!(text(&json!(responds)), text(&step["responds"]), "client answers of {label}");
            assert_eq!(text(&json!(settled)), text(&json!(settled_of(step))), "settled calls of {label}");
        }
        drop(waiting);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_a_thread_ends_the_questions_that_outlive_their_turn() {
    let folder = tempfile::tempdir().unwrap();
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.path().to_path_buf(),
        home: folder.path().to_path_buf(),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: AppServices::not_ready(),
    });
    host.conversation().set_identity(Arc::new(Identity));
    host.conversation().with(&host, |runtime| runtime.registry.bind_thread("t1", "a1", Some("pub-t1"))).unwrap();
    let world = Arc::new(Mutex::new(World { running: true, ..World::default() }));
    let capabilities = Capabilities { provider: "claude".into(), ..Capabilities::default() };
    let client: SharedClient = Arc::new(Mutex::new(Box::new(FakeClient { label: "c1", capabilities, world })));
    let request = server_request(&json!({ "id": 7, "method": "item/tool/call", "subagent": true, "params": {
        "threadId": "t1", "turnId": "turn-1", "callId": "call-1", "namespace": "codebot", "tool": "ask_user",
        "arguments": { "questions": [{ "question": "Which one?" }] },
    } }));
    attention::surface_dynamic_prompt(&host, &client, &request).unwrap();
    let open = || attention::list_pending_prompts(&host).unwrap().as_array().map(Vec::len);
    assert_eq!(open(), Some(1));
    codebot_agent_host::threads::deps::expire_detached(&host, "a1", "pub-other");
    assert_eq!(open(), Some(1), "a question of another thread stays");
    codebot_agent_host::threads::deps::expire_detached(&host, "a1", "pub-t1");
    assert_eq!(open(), Some(0));
}

struct OneTab;

impl AgentBrowser for OneTab {
    fn list_tabs(&self) -> Vec<Value> {
        vec![json!({ "id": "tab-1", "url": "https://example.com/", "ownerAgentId": "a1" })]
    }
    fn tool_can_use_tab(&self, _thread_id: &str, _owner_agent_id: Option<&str>, _tab_id: &str) -> bool {
        true
    }
    fn begin_takeover(&self, _tab_id: &str) -> Result<(), String> {
        Ok(())
    }
    fn takeover_sign_in_arrived(&self, _tab_id: &str) -> Option<bool> {
        Some(false)
    }
}

/// An agent that asked a person to take its only tab.
fn asked_to_take_the_tab(folder: &std::path::Path, reason: &str) -> (Arc<AgentHost>, Vec<Waiting>) {
    let services = AppServices::not_ready();
    services.install_browser(Arc::new(OneTab));
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.to_path_buf(),
        home: folder.to_path_buf(),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services,
    });
    host.conversation().set_identity(Arc::new(Identity));
    host.conversation().with(&host, |runtime| runtime.registry.bind_thread("t1", "a1", Some("pub-t1"))).unwrap();
    let world = Arc::new(Mutex::new(World { running: true, ..World::default() }));
    let capabilities = Capabilities { provider: "codex".into(), ..Capabilities::default() };
    let client: SharedClient = Arc::new(Mutex::new(Box::new(FakeClient { label: "c1", capabilities, world })));
    let client = attention::client_id(&host, &client);
    let browser = attention::browser(&host);
    let request = json!({ "id": 20, "method": "item/tool/call", "params": {
        "threadId": "t1", "turnId": "turn-1", "callId": "call-t", "namespace": "codebot_browser", "tool": "request_takeover",
        "arguments": { "tabId": "tab-1", "reason": reason },
    } });
    let mut waiting: Vec<Waiting> =
        vec![("T".into(), Box::pin(async move { browser.surface_browser_takeover(&client, &request).await }))];
    assert_eq!(poll_waiting(&mut waiting), Vec::<Value>::new(), "the agent waits for the person");
    (host, waiting)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closed_browser_tab_ends_the_question_to_take_control_of_it() {
    let folder = tempfile::tempdir().unwrap();
    let (host, mut waiting) = asked_to_take_the_tab(folder.path(), "captcha");
    host.browser_tabs_closed(vec![json!({ "id": "tab-1" })]).await;
    assert_eq!(poll_waiting(&mut waiting), Vec::<Value>::new(), "another tab closed");
    host.browser_tabs_closed(vec![json!({ "id": "tab-2" })]).await;
    let settled = poll_waiting(&mut waiting);
    assert_eq!(settled.len(), 1, "the agent goes on");
    assert_eq!(settled[0]["value"]["contentItems"][0]["text"], r#"{"status":"cancelled"}"#, "{settled:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_hears_that_no_sign_in_came_from_another_computer() {
    for (from_member, sign_in) in [(true, json!("not-received")), (false, Value::Null)] {
        let folder = tempfile::tempdir().unwrap();
        let (host, mut waiting) = asked_to_take_the_tab(folder.path(), "sign-in-blocked");
        let done = attention::parse_browser_takeover_response(&json!({ "requestId": 20, "decision": "complete" })).unwrap();
        attention::respond_to_browser_takeover(&host, &done, from_member).unwrap();
        let settled = poll_waiting(&mut waiting);
        let answer: Value = serde_json::from_str(settled[0]["value"]["contentItems"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!((&answer["status"], &answer["signIn"]), (&json!("completed"), &sign_in), "{answer}");
    }
}

/// The browser tools take [`attention::browser`] as their `BrowserAttention`.
#[allow(dead_code)]
fn browser_attention_is_the_router_trait(host: &Arc<AgentHost>) -> Arc<dyn BrowserAttention> {
    attention::browser(host)
}

type Gate = (std::sync::mpsc::Sender<()>, Mutex<std::sync::mpsc::Receiver<()>>);

fn gate() -> Gate {
    let (open, wait) = std::sync::mpsc::channel();
    (open, Mutex::new(wait))
}

fn wait_for_gate(gate: &Gate) {
    let _ = gate.1.lock().unwrap().recv_timeout(std::time::Duration::from_secs(20));
}

struct SlowBrowser {
    prepare: Gate,
    submit: Gate,
    typed: Mutex<Vec<String>>,
    cancelled: Mutex<Vec<String>>,
}

impl AgentBrowser for SlowBrowser {
    fn list_tabs(&self) -> Vec<Value> {
        vec![json!({ "id": "tab-1", "url": "https://example.com/", "ownerAgentId": "a1" })]
    }
    fn tool_can_use_tab(&self, _thread_id: &str, _owner_agent_id: Option<&str>, _tab_id: &str) -> bool {
        true
    }
    fn prepare_secret(&self, _thread_id: &str, _owner_agent_id: Option<&str>, _args: &Value) -> Result<AgentSecretPrepared, Option<String>> {
        wait_for_gate(&self.prepare);
        Ok(AgentSecretPrepared {
            handle: "secret-1".into(),
            method: "password".into(),
            origin: "https://example.com".into(),
            digits: 6,
            agent_scripted_origin: false,
            vault_fillable: true,
            with_code: false,
        })
    }
    fn cancel_secret(&self, handle: &str) {
        self.cancelled.lock().unwrap().push(handle.to_string());
    }
    fn submit_secret(&self, _handle: &str, secret: &str, _vault: bool, _code: Option<&str>) -> Result<String, String> {
        wait_for_gate(&self.submit);
        self.typed.lock().unwrap().push(secret.to_string());
        Ok("submitted".into())
    }
}

fn asked_for_a_password(folder: &std::path::Path) -> (Arc<AgentHost>, Arc<SlowBrowser>, tokio::task::JoinHandle<Value>, tokio::sync::mpsc::UnboundedReceiver<Value>) {
    let services = AppServices::not_ready();
    let slow = Arc::new(SlowBrowser { prepare: gate(), submit: gate(), typed: Mutex::default(), cancelled: Mutex::default() });
    services.install_browser(slow.clone());
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.to_path_buf(),
        home: folder.to_path_buf(),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: services.clone(),
    });
    host.conversation().set_identity(Arc::new(Identity));
    host.conversation().with(&host, |runtime| runtime.registry.bind_thread("t1", "a1", Some("pub-t1"))).unwrap();
    let (seen, events) = tokio::sync::mpsc::unbounded_channel();
    let subscription = services.agent_events().subscribe(move |name, args| {
        if name == "event" && args[0]["type"] == "browser-takeover-requested" {
            let _ = seen.send(args[0]["request"].clone());
        }
    });
    let world = Arc::new(Mutex::new(World { running: true, ..World::default() }));
    let capabilities = Capabilities { provider: "codex".into(), ..Capabilities::default() };
    let client: SharedClient = Arc::new(Mutex::new(Box::new(FakeClient { label: "c1", capabilities, world })));
    let client = attention::client_id(&host, &client);
    let browser = attention::browser(&host);
    let request = json!({ "id": 21, "method": "item/tool/call", "params": {
        "threadId": "t1", "turnId": "turn-1", "callId": "call-s", "namespace": "codebot_browser", "tool": "submit_secret",
        "arguments": { "tabId": "tab-1", "method": "password", "targets": [{ "kind": "css", "selector": "#password" }], "submission": "enter" },
    } });
    let call = tokio::spawn(async move {
        let _subscription = subscription;
        browser.surface_browser_takeover(&client, &request).await
    });
    (host, slow, call, events)
}

async fn other_chats_go_on(host: &Arc<AgentHost>) {
    let listed = host.run(|host| async move { attention::list_pending_prompts(&host).unwrap() });
    assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(5), listed).await.expect("the other chats wait").unwrap(), json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_does_not_stop_the_other_chats() {
    let folder = tempfile::tempdir().unwrap();
    let (host, slow, call, mut events) = asked_for_a_password(folder.path());
    other_chats_go_on(&host).await;
    let cards = || {
        let attention = attention::step(&host, |registry, _| registry.runtime_attention()).unwrap();
        attention["pendingBrowserTakeovers"].as_array().map(Vec::len)
    };
    assert_eq!(cards(), Some(0));
    slow.prepare.0.send(()).unwrap();
    let request = events.recv().await.unwrap();
    assert_eq!(cards(), Some(1));
    let response = attention::parse_local_browser_secret_response(
        &json!({ "requestId": request["requestId"], "agentId": "a1", "decision": "submit", "secret": "correct horse" }),
    )
    .unwrap();
    let answering = host.clone();
    let answer = tokio::spawn(async move {
        answering.run(move |host| async move { attention::respond_to_browser_secret(&host, &response).await.map_err(|error| error.message) }).await.unwrap()
    });
    other_chats_go_on(&host).await;
    assert!(slow.typed.lock().unwrap().is_empty());
    slow.submit.0.send(()).unwrap();
    assert_eq!(answer.await.unwrap(), Ok(()));
    let result = call.await.unwrap();
    assert_eq!(result["success"], true, "{result}");
    assert_eq!(*slow.typed.lock().unwrap(), ["correct horse"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_that_ends_early_shows_no_card() {
    let folder = tempfile::tempdir().unwrap();
    let (host, slow, call, mut events) = asked_for_a_password(folder.path());
    other_chats_go_on(&host).await;
    let waits = async {
        while !attention::step(&host, |registry, _| registry.has_attention_for("a1")).unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), waits).await.unwrap();
    attention::step(&host, |registry, ports| registry.clear_browser_takeovers(ports, None)).unwrap();
    call.await.unwrap();
    slow.prepare.0.send(()).unwrap();
    let cancelled = async {
        while slow.cancelled.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), cancelled).await.expect("the prepared fields stay");
    assert!(events.try_recv().is_err());
    assert!(slow.typed.lock().unwrap().is_empty());
}
