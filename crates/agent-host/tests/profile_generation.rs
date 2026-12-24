//! `agent:generate-profile` and `agent:ask-side-question` (AGENT-MODEL): the tool-less generation, the answer fold, the
//! profile check and the side-question prompt, replayed against `tests/fixtures/ts-profile-generation.json`, which
//! `tests/ts/record-profile-generation.ts` records from the real TypeScript functions on a scripted client. No model,
//! no network.
use async_trait::async_trait;
use codebot_agent_host::profile::generation::{self, GenerationFailure};
use codebot_agent_host::profile::side_question::side_question_prompt;
use codebot_agent_host::providers::client::{ClientFailure, ClientHandle, RuntimeClient, RuntimeEvent};
use codebot_runtime::agent_client::Capabilities;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

/// The scripted app-server: `config/read` lists one MCP server; after `turn/start` it sends `events`.
struct Fake {
    events: Vec<Value>,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    trace: Mutex<Vec<Value>>,
    running: AtomicBool,
    /// `turn/start` never answers.
    hang: bool,
}

impl Fake {
    fn new(events: Vec<Value>, hang: bool) -> Arc<Self> {
        let (sender, receiver) = mpsc::unbounded_channel();
        Arc::new(Self { events, sender, receiver: Mutex::new(Some(receiver)), trace: Mutex::default(), running: AtomicBool::new(false), hang })
    }

    fn push(&self, entry: Value) {
        self.trace.lock().unwrap_or_else(PoisonError::into_inner).push(entry);
    }

    fn event(event: &Value) -> RuntimeEvent {
        if let Some(request) = event.get("request") {
            RuntimeEvent::Request { id: request["id"].clone(), method: request["method"].as_str().unwrap_or_default().into(), params: request["params"].clone() }
        } else if event.get("exit").is_some() {
            RuntimeEvent::Exit { message: "gone".into(), detail: None, process_exit: true }
        } else {
            RuntimeEvent::Notification { method: event["method"].as_str().unwrap_or_default().into(), params: event["params"].clone() }
        }
    }
}

fn normalize(mut value: Value) -> Value {
    if let Some(cwd) = value.get_mut("cwd") {
        *cwd = json!("<cwd>");
    }
    value
}

#[async_trait]
impl RuntimeClient for Fake {
    fn provider(&self) -> &str {
        "codex"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities { provider: "codex".into(), ..Capabilities::default() }
    }
    fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
    fn start(&self) -> Result<(), String> {
        self.push(json!(["start"]));
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }
    async fn request(&self, method: &str, params: Value, _timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        self.push(json!(["request", method, normalize(params)]));
        Ok(match method {
            "thread/start" => json!({ "thread": { "id": "T1" } }),
            "config/read" => json!({ "config": { "mcp_servers": { "docs": {} } } }),
            "turn/start" => {
                if self.hang {
                    std::future::pending::<()>().await;
                }
                for event in &self.events {
                    let _ = self.sender.send(Self::event(event));
                }
                json!({})
            }
            _ => json!({}),
        })
    }
    fn notify(&self, method: &str, _params: Option<Value>) {
        self.push(json!(["notify", method]));
    }
    fn respond(&self, _id: &Value, _result: Value) {}
    fn respond_error(&self, id: &Value, code: i64, message: &str, _data: Option<Value>) {
        self.push(json!(["respondError", id, { "code": code, "message": message }]));
    }
    async fn stop(&self) {
        self.push(json!(["stop"]));
        self.running.store(false, Ordering::SeqCst);
    }
    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        self.receiver.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

fn model() -> Value {
    json!({ "id": "m1", "provider": "codex", "defaultReasoningEffort": "low", "supportedReasoningEfforts": ["low"] })
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/ts-profile-generation.json")).expect("the fixture is JSON")
}

async fn run_text(fake: &Arc<Fake>, prompt: &str, cancelled: bool, timeout: Duration) -> Result<String, GenerationFailure> {
    let handle = ClientHandle::new(fake.clone(), None);
    generation::generate_text_without_tools(&handle, &model(), prompt, &move || cancelled, timeout).await
}

#[tokio::test(flavor = "multi_thread")]
async fn generation_replays_the_ts_cases() {
    for case in fixture()["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().unwrap_or_default();
        let fake = Fake::new(case["events"].as_array().cloned().unwrap_or_default(), false);
        let sections = case["sections"].clone();
        let profile = case["kind"] == "profile";
        let prompt = if profile {
            let input = &case["input"];
            generation::profile_prompt(input["prompt"].as_str().unwrap_or_default(), input.get("draft").filter(|draft| !draft.is_null()), &sections)
        } else {
            "the prompt".to_string()
        };
        let cancelled = case["cancelled"] == true;
        let outcome = run_text(&fake, &prompt, cancelled, Duration::from_secs(10)).await;
        let (ok, error, limit) = match outcome {
            Err(GenerationFailure::UsageLimit { resets_at, message }) => (None, Some(message), Some(resets_at)),
            Err(GenerationFailure::Failed(message) | GenerationFailure::Refused { message, .. }) => (None, Some(message), None),
            Ok(answer) if profile => match generation::decode_answer(&answer, &sections) {
                Ok(draft) => (Some(Value::Object(draft)), None, None),
                Err(failure) => (None, Some(failure.message().to_string()), None),
            },
            Ok(answer) => (Some(json!(answer)), None, None),
        };
        assert_eq!(ok.unwrap_or(Value::Null), case["ok"], "{name}: result");
        assert_eq!(error.map(Value::String).unwrap_or(Value::Null), case["error"], "{name}: error");
        let expected_limit = case["usageLimit"].get("resetsAt").map(|at| at.as_f64());
        assert_eq!(limit, expected_limit, "{name}: usage limit");
        let trace = Value::Array(fake.trace.lock().unwrap_or_else(PoisonError::into_inner).clone());
        assert_eq!(trace, case["trace"], "{name}: calls on the client");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_that_never_answers_times_out_and_still_stops_the_client() {
    let fake = Fake::new(vec![], true);
    let outcome = run_text(&fake, "p", false, Duration::from_millis(200)).await;
    assert_eq!(outcome, Err(GenerationFailure::Failed("Profile generation timed out. Try again.".into())));
    let trace = fake.trace.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(trace.last(), Some(&json!(["stop"])));
}

#[test]
fn the_side_question_prompt_replays_the_ts_text() {
    for case in fixture()["sidePrompts"].as_array().expect("prompts") {
        let agent = &case["agent"];
        let input = &case["input"];
        let text = |value: &Value, key: &str| value[key].as_str().unwrap_or_default().to_string();
        let prompt = side_question_prompt(
            &text(agent, "name"),
            &text(agent, "title"),
            &text(agent, "description"),
            case["messages"].as_array().expect("messages"),
            &text(input, "question"),
            input["earlier"].as_array().expect("earlier"),
        );
        assert_eq!(Value::String(prompt), case["prompt"]);
    }
}
