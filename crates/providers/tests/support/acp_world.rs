//! A facade with a hand-made agent in this process. Tests pause the clock, so hours pass at once.
#![allow(dead_code)]

use codebot_providers::acp::{AcpClient, AcpConfig};
use codebot_providers::acp_facade::{AcpFacade, FacadeEvent, FacadeOptions};
use codebot_providers::acp_flavor::Flavor;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

pub struct World {
    pub facade: AcpFacade,
    pub events: mpsc::UnboundedReceiver<FacadeEvent>,
    pub heard: Arc<Mutex<Vec<Value>>>,
    pub say: mpsc::UnboundedSender<Value>,
}

pub fn world(flavor: Flavor, confined: bool, answers: Value) -> World {
    let grok = flavor == Flavor::Grok;
    world_with(flavor, FacadeOptions { label: "Agent".into(), confined, grok, ..FacadeOptions::default() }, answers)
}

/// An agent that answers each method in `answers` (a list gives one answer after the other) and leaves the rest to the
/// test.
pub fn world_with(flavor: Flavor, options: FacadeOptions, answers: Value) -> World {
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
    let (facade, events) = AcpFacade::with_options(client, events, flavor, options);
    World { facade, events, heard, say }
}

pub fn answers(more: Value) -> Value {
    let capabilities = json!({"loadSession": true, "sessionCapabilities": {"resume": {}, "close": {}, "list": {}}});
    let mut answers = json!({
        "initialize": {"result": {"protocolVersion": 1, "agentCapabilities": capabilities, "authMethods": []}},
        "session/new": [{"result": {"sessionId": "probe"}}, {"result": {"sessionId": "s1"}}, {"result": {"sessionId": "s2"}}],
        "session/close": {"result": {}},
    });
    answers.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    answers
}

pub fn text(text: &str) -> Value {
    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}})
}

impl World {
    pub async fn thread(&self) -> String {
        self.facade.initialize().await.unwrap();
        self.facade.thread_start("/w").await.unwrap()
    }

    pub async fn turn(&self, thread: &str) -> String {
        self.facade.turn_start(thread, "hi").await.unwrap()
    }

    pub fn update(&self, update: Value) {
        self.note("session/update", json!({"sessionId": "s1", "update": update}));
    }

    pub fn note(&self, method: &str, params: Value) {
        self.say.send(json!({"jsonrpc": "2.0", "method": method, "params": params})).unwrap();
    }

    pub fn ask(&self, id: u64, method: &str, params: Value) {
        self.say.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).unwrap();
    }

    /// The first message of the client that passes `test`.
    pub async fn hears(&self, what: &str, test: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..500 {
            if let Some(message) = self.heard.lock().unwrap().iter().find(|message| test(message)) {
                return message.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the agent never got {what}: {:?}", self.heard.lock().unwrap());
    }

    pub async fn reply(&self, id: u64) -> Value {
        self.hears("the answer", |message| message["id"] == json!(id) && message.get("method").is_none()).await["result"].clone()
    }

    pub async fn end_prompt(&self, session: &str, answer: Value) {
        let of = session.to_string();
        let prompt = self.hears("the prompt", |message| message["method"] == "session/prompt" && message["params"]["sessionId"] == json!(of)).await;
        self.answer(&prompt, answer);
    }

    /// The message `number` (from 0) that the agent got for any session.
    pub async fn prompt(&self, number: usize) -> Value {
        for _ in 0..500 {
            let prompts = self.heard_all("session/prompt");
            if let Some(prompt) = prompts.get(number) {
                return prompt.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the agent never got message {number}");
    }

    pub fn answer(&self, request: &Value, mut answer: Value) {
        answer["jsonrpc"] = json!("2.0");
        answer["id"] = request["id"].clone();
        self.say.send(answer).unwrap();
    }

    pub fn heard_all(&self, method: &str) -> Vec<Value> {
        self.heard.lock().unwrap().iter().filter(|message| message["method"] == method).cloned().collect()
    }

    pub async fn event<T>(&mut self, what: &str, mut take: impl FnMut(FacadeEvent) -> Option<T>) -> T {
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

    pub async fn told(&mut self, method: &str) -> Value {
        self.event(method, |event| match event {
            FacadeEvent::Notification(note) if note.method == method => Some(note.params),
            _ => None,
        })
        .await
    }

    pub async fn asked(&mut self) -> (String, String, Value) {
        self.event("request", |event| match event {
            FacadeEvent::Request { id, method, params } => Some((id, method, params)),
            _ => None,
        })
        .await
    }

    pub async fn given_up(&mut self) -> (String, bool) {
        self.event("cancelled request", |event| match event {
            FacadeEvent::RequestCancelled { id, provider_stopped_waiting } => Some((id, provider_stopped_waiting)),
            _ => None,
        })
        .await
    }

    /// The status of the turn that ends next, and the text of its `error` note.
    pub async fn ended(&mut self) -> (String, Value) {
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

    pub async fn exit(&mut self) -> String {
        self.event("exit", |event| match event {
            FacadeEvent::Exit { message, .. } => Some(message),
            _ => None,
        })
        .await
    }

    pub async fn resume(&self) -> Result<Value, String> {
        self.facade.request("thread/resume", &json!({"threadId": "s1", "cwd": "/w"})).await.map_err(|error| error.to_string())
    }
}
