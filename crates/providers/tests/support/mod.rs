#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use codebot_providers::acp::{AcpClient, AcpConfig};
use codebot_providers::acp_facade::{AcpFacade, FacadeEvent, FacadeOptions};
use codebot_providers::acp_flavor::Flavor;
use regex::{Captures, Regex};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

pub const INIT: &str = r#"{"clientInfo": {"name": "codebot", "title": "CodeBot", "version": "0.1.0"}}"#;
const WAIT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Default)]
pub struct Served {
    pub loads: usize,
    pub lists_since_load: usize,
}

pub struct Agent {
    updated_at: &'static [&'static str],
    allowed: watch::Receiver<usize>,
    served: watch::Sender<Served>,
}

impl Agent {
    fn sessions(&self) -> Value {
        let served = *self.served.borrow();
        let allowed = *self.allowed.borrow();
        let index = if served.loads < allowed { Some(served.loads) } else { served.loads.checked_sub(1) };
        let updated_at = match (index, self.updated_at.len()) {
            (Some(at), len) if len > 0 => json!(self.updated_at[at.min(len - 1)]),
            _ => Value::Null,
        };
        self.served.send_modify(|served| served.lists_since_load += 1);
        json!({"sessions": [
            {"sessionId": "s-1", "cwd": "/w/disc", "title": null, "updatedAt": updated_at},
            {"sessionId": "s-2", "cwd": "/w", "title": null, "updatedAt": updated_at},
        ]})
    }
}

pub struct Gate {
    allowed: watch::Sender<usize>,
    served: watch::Receiver<Served>,
    stop: oneshot::Sender<()>,
    agent: JoinHandle<()>,
}

impl Gate {
    pub fn allow(&self, loads: usize) {
        self.allowed.send_replace(loads);
    }

    pub async fn until(&mut self, test: impl Fn(&Served) -> bool) {
        tokio::time::timeout(WAIT, self.served.wait_for(test))
            .await
            .expect("timed out waiting for the agent")
            .expect("the agent stopped");
    }
}

pub struct Run {
    pub facade: AcpFacade,
    events: UnboundedReceiver<FacadeEvent>,
    pub results: Vec<Value>,
    pub seen: Vec<Value>,
}

pub fn event_json(event: &FacadeEvent) -> Value {
    match event {
        FacadeEvent::Notification(note) => json!({"event": "notification", "method": note.method, "params": note.params}),
        FacadeEvent::Diagnostic(message) => json!({"event": "diagnostic", "message": message}),
        FacadeEvent::Request { method, params, .. } => json!({"event": "request", "method": method, "params": params}),
        FacadeEvent::RequestCancelled { .. } => json!({"event": "requestCancelled"}),
        FacadeEvent::Exit { message, .. } => json!({"event": "exit", "message": message}),
    }
}

pub fn completed(event: &Value) -> bool {
    event["event"] == "notification" && event["method"] == "turn/completed"
}

impl Run {
    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        let answer = match self.facade.request(method, &params).await {
            Ok(result) => json!({"method": method, "ok": true, "result": result}),
            Err(error) => json!({"method": method, "ok": false, "error": error.to_string()}),
        };
        self.drain();
        self.results.push(answer.clone());
        answer
    }

    pub fn drain(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.seen.push(event_json(&event));
        }
    }

    pub async fn until(&mut self, test: impl Fn(&[Value]) -> bool) {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            self.drain();
            if test(&self.seen) {
                return;
            }
            let event = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .expect("timed out waiting for an event")
                .expect("the event stream closed");
            self.seen.push(event_json(&event));
        }
    }

    pub async fn wait(&mut self, test: impl Fn(&Value) -> bool) -> Value {
        self.until(|seen| seen.iter().any(&test)).await;
        self.seen.iter().find(|event| test(event)).cloned().unwrap()
    }

    pub async fn turns_completed(&mut self, count: usize) {
        self.until(|seen| seen.iter().filter(|event| completed(event)).count() >= count).await;
    }

    pub async fn start(&mut self) -> String {
        self.call("initialize", serde_json::from_str(INIT).unwrap()).await;
        let started = self.call("thread/start", json!({"cwd": "/w", "runtimeWorkspaceRoots": ["/w"]})).await;
        started["result"]["thread"]["id"].as_str().unwrap().to_string()
    }

    pub async fn prompt(&mut self, thread: &str, text: &str) -> Value {
        self.call("turn/start", json!({"threadId": thread, "input": [{"type": "text", "text": text, "text_elements": []}]})).await
    }
}

pub fn fixture(name: &str, extension: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/ts-session-{name}.{extension}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dir {
    Out,
    In,
    Run,
}

fn script(name: &str) -> (Vec<(Dir, Value)>, Option<Value>) {
    let mut lists = HashSet::new();
    let mut list_params = None;
    let mut steps = Vec::new();
    for line in fixture(name, "jsonl").lines().filter(|line| !line.trim().is_empty()) {
        let entry: Value = serde_json::from_str(line).unwrap();
        let message = entry["msg"].clone();
        let dir = match entry["dir"].as_str() {
            Some("out" | "respond") => Dir::Out,
            Some("in") => Dir::In,
            Some("run") => Dir::Run,
            other => panic!("unexpected trace direction {other:?}"),
        };
        if dir == Dir::Out && message["method"] == "session/list" {
            lists.insert(message["id"].to_string());
            list_params = Some(message["params"].clone());
            continue;
        }
        if dir == Dir::In && message.get("method").is_none() && lists.contains(&message["id"].to_string()) {
            continue;
        }
        steps.push((dir, message));
    }
    (steps, list_params)
}

type HoldTest = Box<dyn Fn(&Value, &HashMap<String, Value>) -> bool + Send + Sync>;

pub struct Hold {
    test: HoldTest,
    delay: Duration,
}

impl Hold {
    pub fn answer_to_prompt(text: &'static str, delay: Duration) -> Hold {
        Hold {
            test: Box::new(move |message, asked| {
                message.get("method").is_none()
                    && asked.get(&message["id"].to_string()).is_some_and(|request| {
                        request["method"] == "session/prompt" && request["params"]["prompt"][0]["text"] == text
                    })
            }),
            delay,
        }
    }

    pub fn request(method: &'static str, delay: Duration) -> Hold {
        Hold { test: Box::new(move |message, _| message["method"] == method), delay }
    }
}

pub struct Setup {
    pub name: &'static str,
    pub flavor: Flavor,
    pub options: FacadeOptions,
    pub updated_at: &'static [&'static str],
    pub allowed: usize,
    pub holds: Vec<Hold>,
    pub run_log: Option<PathBuf>,
    pub env: Vec<(String, String)>,
}

impl Setup {
    pub fn new(name: &'static str, flavor: Flavor, options: FacadeOptions) -> Setup {
        Setup { name, flavor, options, updated_at: &[], allowed: usize::MAX, holds: Vec::new(), run_log: None, env: Vec::new() }
    }
}

async fn wait_for_run(log: &PathBuf, count: usize, argv: &Value) {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let runs: Vec<Value> = std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        if runs.len() >= count {
            assert_eq!(&runs[count - 1], argv, "the facade ran another command than the TS client");
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "the facade did not run {argv}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn play(setup_name: &'static str, holds: Vec<Hold>, run_log: Option<PathBuf>, agent: Agent, io: DuplexStream, mut stop: oneshot::Receiver<()>) {
    let (steps, list_params) = script(setup_name);
    let (read, mut write) = tokio::io::split(io);
    let mut lines = BufReader::new(read).lines();
    let mut ids: HashMap<String, Value> = HashMap::new();
    let mut asked: HashMap<String, Value> = HashMap::new();
    let mut runs = 0usize;
    let mut steps = steps.into_iter().peekable();
    loop {
        while let Some((Dir::In | Dir::Run, _)) = steps.peek() {
            let (dir, mut message) = steps.next().unwrap();
            if dir == Dir::Run {
                runs += 1;
                let log = run_log.as_ref().unwrap_or_else(|| panic!("{setup_name}: the TS client ran a command, the test gave no run log"));
                wait_for_run(log, runs, &message["argv"]).await;
                continue;
            }
            let delay = holds.iter().find(|hold| (hold.test)(&message, &asked)).map(|hold| hold.delay);
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            if message.get("method").is_none() {
                message["id"] = ids.get(&message["id"].to_string()).cloned().unwrap_or_else(|| message["id"].clone());
            }
            write.write_all(format!("{message}\n").as_bytes()).await.unwrap();
        }
        let line = match steps.peek() {
            Some((_, want)) => tokio::time::timeout(WAIT, lines.next_line())
                .await
                .unwrap_or_else(|_| panic!("the facade did not write {want}"))
                .unwrap(),
            None => tokio::select! {
                _ = &mut stop => return,
                line = lines.next_line() => line.unwrap(),
            },
        };
        let line = line.unwrap_or_else(|| panic!("the facade closed the connection"));
        let mut got: Value = serde_json::from_str(&line).unwrap();
        if got["method"] == "session/list" {
            let recorded = list_params.as_ref().unwrap_or_else(|| panic!("the facade listed sessions, the TS client did not: {line}"));
            assert_eq!(&got["params"], recorded, "the facade listed sessions with other parameters");
            let answer = json!({"jsonrpc": "2.0", "id": got["id"], "result": agent.sessions()});
            write.write_all(format!("{answer}\n").as_bytes()).await.unwrap();
            continue;
        }
        let Some((_, mut want)) = steps.next() else { panic!("the facade wrote a line the TS client did not: {line}") };
        if want.get("method").is_some()
            && let Some(id) = want.get("id")
        {
            asked.insert(id.to_string(), want.clone());
        }
        if let Some(id) = got.get("id").cloned() {
            ids.insert(want["id"].to_string(), id);
        }
        for message in [&mut got, &mut want] {
            message.as_object_mut().unwrap().remove("id");
        }
        assert_eq!(got, want, "the facade wrote another line than the TS client");
        if want["method"] == "session/load" {
            agent.served.send_modify(|served| *served = Served { loads: served.loads + 1, lists_since_load: 0 });
        }
    }
}

pub fn scenario(setup: Setup) -> (Run, Gate) {
    let (client_side, agent_side) = tokio::io::duplex(1 << 20);
    let (client_read, client_write) = tokio::io::split(client_side);
    let (client, events) = AcpClient::new(AcpConfig {
        executable: String::new(),
        args: Vec::new(),
        extra_env: setup.env,
        label: "fake".into(),
        request_timeout: Duration::from_secs(10),
        prepared: None,
    });
    client.attach(client_read, client_write);
    let (facade, out) = AcpFacade::with_options(client, events, setup.flavor, setup.options);
    let (allowed_tx, allowed_rx) = watch::channel(setup.allowed);
    let (served_tx, served_rx) = watch::channel(Served::default());
    let (stop_tx, stop_rx) = oneshot::channel();
    let agent = Agent { updated_at: setup.updated_at, allowed: allowed_rx, served: served_tx };
    let handle = tokio::spawn(play(setup.name, setup.holds, setup.run_log, agent, agent_side, stop_rx));
    let run = Run { facade, events: out, results: Vec::new(), seen: Vec::new() };
    (run, Gate { allowed: allowed_tx, served: served_rx, stop: stop_tx, agent: handle })
}

pub fn normalize(value: &Value) -> Value {
    let uuid = Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap();
    let silent = Regex::new(r"sent nothing for [0-9]+ ms").unwrap();
    let mut known: Vec<String> = Vec::new();
    let serialized = value.to_string();
    let text = uuid.replace_all(&serialized, |found: &Captures| {
        let id = found[0].to_string();
        let at = known.iter().position(|seen| *seen == id).unwrap_or_else(|| {
            known.push(id);
            known.len() - 1
        });
        format!("<uuid-{at}>")
    });
    let text = silent.replace_all(&text, "sent nothing for <ms> ms");
    serde_json::from_str(&text).unwrap()
}

pub async fn finish(name: &str, mut run: Run, gate: Gate, replacements: &[(&str, &str)]) {
    tokio::time::sleep(Duration::from_millis(100)).await;
    run.drain();
    let _ = gate.stop.send(());
    gate.agent.await.expect("the recorded exchange did not complete");
    let mut recorded = fixture(name, "json");
    for (from, to) in replacements {
        recorded = recorded.replace(from, to);
    }
    let recorded: Value = serde_json::from_str(&recorded).unwrap();
    let want = normalize(&json!({"events": recorded["events"], "results": recorded["results"]}));
    let got = normalize(&json!({"events": run.seen, "results": run.results}));
    assert_eq!(got["results"], want["results"], "{name}: answers differ");
    assert_eq!(got["events"], want["events"], "{name}: events differ");
}
