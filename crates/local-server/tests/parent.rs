//! The core's process layer as the desktop app (`workspace:local-server-process.*` of `codebot_workspace`, through the
//! real bridge server loop) against the local server child: this crate's probe (`src/bin/probe.rs`) and, when
//! `CODEBOT_PARITY_NODE` names a Node 22+ executable, the Electron child's code (`tools/ts-child.ts`). Both children
//! run the same scenarios; their output lines and their logs (the calls of the services, the warnings, the answers)
//! must be the same.
//!
//! Covered: the variables and the data folder, control lines before the start (dropped), READY, the command schema
//! (lines that are not commands are ignored), publish and unpublish one at a time in order, the members requests (one
//! request for callers at the same time, the answer, members-unavailable, the time limit, a list nobody asked for),
//! the marketplace requests (value, error, download, a download without bytes, a refused method, the time limit, late
//! and unknown answers), the WORKING delay, and the end: end of the control input, SIGTERM, a crash, a start that
//! fails, a process that is no child, a data folder in use.
use codebot_bridge::server::{Registry, ServerConfig, serve};
use codebot_local_server::protocol::{MARKETPLACE_REQUEST_PREFIX, MEMBERS_REQUEST, WORKING_PREFIX, env};
use codebot_workspace::children::{END_INPUT, EXIT_EVENT, KILL, LINE_EVENT, SPAWN, WRITE};
use codebot_workspace::{Workspace, WorkspaceConfig, register};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

const SECRET: &str = "owner-secret-of-the-test";
const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The child variables the desktop app gives.
#[derive(Clone, Copy, PartialEq)]
enum Variables {
    Child,
    /// None of them: the normal app.
    None,
    /// `CODEBOT_LOCAL_SERVER_CHILD=1` with a relative agent root: no child either.
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Rust,
    TypeScript,
}

fn kinds() -> Vec<Kind> {
    match std::env::var("CODEBOT_PARITY_NODE") {
        Ok(_) => vec![Kind::Rust, Kind::TypeScript],
        Err(_) => {
            eprintln!("CODEBOT_PARITY_NODE is not set: only the Rust child runs");
            vec![Kind::Rust]
        }
    }
}

/// The desktop app's side: the bridge connection to the process layer.
struct Parent {
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    next: u64,
    output: VecDeque<String>,
    exit: Option<Value>,
    _workspace: std::sync::Arc<Workspace>,
}

impl Parent {
    async fn new() -> Self {
        let workspace = Workspace::new(WorkspaceConfig::default());
        let mut registry = Registry::with_builtin();
        register(&mut registry, workspace.clone());
        let (client, server_side) = tokio::io::duplex(1 << 20);
        let (sr, sw) = tokio::io::split(server_side);
        tokio::spawn(serve(BufReader::new(sr), sw, registry, ServerConfig::default(), CancellationToken::new()));
        let (cr, write) = tokio::io::split(client);
        let mut lines = BufReader::new(cr).lines();
        let _ready = lines.next_line().await.unwrap().unwrap();
        Self { write, lines, next: 0, output: VecDeque::new(), exit: None, _workspace: workspace }
    }

    fn take_event(&mut self, message: &Value) {
        match message["event"].as_str() {
            Some(LINE_EVENT) => self.output.push_back(message["payload"]["line"].as_str().unwrap().to_owned()),
            Some(EXIT_EVENT) => self.exit = Some(message["payload"].clone()),
            _ => {}
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        let request = json!({ "id": id, "method": method, "params": params });
        self.write.write_all(format!("{request}\n").as_bytes()).await.unwrap();
        loop {
            let line = tokio::time::timeout(Duration::from_secs(30), self.lines.next_line()).await.unwrap().unwrap().unwrap();
            let message: Value = serde_json::from_str(&line).unwrap();
            if message.get("event").is_some() {
                self.take_event(&message);
            } else if message["id"] == id {
                assert!(message.get("error").is_none(), "{method}: {message}");
                return message["result"].clone();
            }
        }
    }

    /// Reads events for at most `wait`.
    async fn pump(&mut self, wait: Duration) {
        let deadline = tokio::time::Instant::now() + wait;
        while let Ok(Ok(Some(line))) = tokio::time::timeout_at(deadline, self.lines.next_line()).await {
            let message: Value = serde_json::from_str(&line).unwrap();
            self.take_event(&message);
        }
    }

    /// The next output line of the child, within `wait`.
    async fn line(&mut self, wait: Duration) -> String {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if let Some(line) = self.output.pop_front() {
                return line;
            }
            let next = tokio::time::timeout_at(deadline, self.lines.next_line()).await;
            let line = next.expect("an output line in time").unwrap().expect("the bridge is open");
            let message: Value = serde_json::from_str(&line).unwrap();
            self.take_event(&message);
        }
    }

    /// The exit event, within `wait`.
    async fn exited(&mut self, wait: Duration) -> Value {
        let deadline = tokio::time::Instant::now() + wait;
        while self.exit.is_none() {
            let next = tokio::time::timeout_at(deadline, self.lines.next_line()).await;
            let line = next.expect("the exit in time").unwrap().expect("the bridge is open");
            let message: Value = serde_json::from_str(&line).unwrap();
            self.take_event(&message);
        }
        self.exit.clone().unwrap()
    }

    async fn send(&mut self, line: &str) {
        let written = self.call(WRITE, json!({ "id": "child", "data": format!("{line}\n") })).await;
        assert_eq!(written["written"], true);
    }
}

/// One child: its folders, its probe folder and the parent that started it.
struct Run {
    kind: Kind,
    root: tempfile::TempDir,
    probe: PathBuf,
    triggers: usize,
    parent: Parent,
}

fn base_environment(probe: &Path) -> serde_json::Map<String, Value> {
    let mut environment = serde_json::Map::new();
    for name in ["PATH", "HOME", "TMPDIR", "LANG", "SystemRoot", "TEMP", "USERPROFILE"] {
        if let Ok(value) = std::env::var(name) {
            environment.insert(name.to_owned(), Value::String(value));
        }
    }
    environment.insert("CODEBOT_LOCAL_SERVER_PROBE".to_owned(), json!(probe));
    environment
}

impl Run {
    async fn start(kind: Kind, config: Value, variables: Variables, user_data: Option<&Path>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(root.path()).unwrap();
        let probe = base.join("probe");
        std::fs::create_dir_all(probe.join("triggers")).unwrap();
        std::fs::write(probe.join("config.json"), config.to_string()).unwrap();
        let user_data = user_data.map_or_else(|| base.join("user-data"), Path::to_path_buf);
        let agents = base.join("agents");
        std::fs::create_dir_all(&user_data).unwrap();
        std::fs::create_dir_all(&agents).unwrap();
        let mut environment = base_environment(&probe);
        if variables != Variables::None {
            let agent_root = if variables == Variables::Child { json!(agents) } else { json!("relative/agents") };
            environment.insert(env::CHILD.into(), json!("1"));
            environment.insert(env::AGENT_ROOT.into(), agent_root);
            environment.insert(env::RUNTIME_ROOT.into(), json!(base.join("runtimes")));
            environment.insert(env::NAME.into(), json!("Design studio"));
            environment.insert(env::SECRET.into(), json!(SECRET));
        }
        let user_data_switch = format!("--user-data-dir={}", user_data.display());
        let (executable, args, cwd) = match kind {
            Kind::Rust => (env!("CARGO_BIN_EXE_codebot-local-server-probe").to_owned(), vec![user_data_switch], None),
            Kind::TypeScript => {
                let repository = std::fs::canonicalize(REPOSITORY).unwrap();
                let script = repository.join("crates/local-server/tools/ts-child.ts");
                let node = std::env::var("CODEBOT_PARITY_NODE").unwrap();
                let args = vec!["--import".into(), "tsx".into(), script.display().to_string(), user_data_switch];
                (node, args, Some(repository.display().to_string()))
            }
        };
        let mut parent = Parent::new().await;
        let spawned = parent
            .call(SPAWN, json!({ "id": "child", "executable": executable, "args": args, "env": environment, "cwd": cwd, "controlFd": if cfg!(windows) { 3 } else { 0 } }))
            .await;
        assert!(spawned["pid"].as_u64().is_some(), "{spawned}");
        Self { kind, root, probe, triggers: 0, parent }
    }

    fn trigger(&mut self, value: Value) {
        self.triggers += 1;
        let name = format!("{:04}", self.triggers);
        let folder = self.probe.join("triggers");
        std::fs::write(folder.join(format!("{name}.tmp")), value.to_string()).unwrap();
        std::fs::rename(folder.join(format!("{name}.tmp")), folder.join(format!("{name}.json"))).unwrap();
    }

    fn log(&self) -> Vec<Value> {
        // The child may be in the middle of a write: only lines that end with `\n` are whole.
        let text = std::fs::read_to_string(self.probe.join("log.jsonl")).unwrap_or_default();
        let whole = text.rfind('\n').map_or("", |end| &text[..end]);
        whole.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    /// Waits until the log has an entry like `probe` (every key of `probe` equal).
    async fn logged(&self, probe: Value) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let found = self.log().into_iter().find(|entry| {
                probe.as_object().unwrap().iter().all(|(key, value)| entry.get(key) == Some(value))
            });
            if let Some(entry) = found {
                return entry;
            }
            assert!(Instant::now() < deadline, "{:?}: no log entry like {probe}; log: {:#?}", self.kind, self.log());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn user_data(&self) -> PathBuf {
        std::fs::canonicalize(self.root.path()).unwrap().join("user-data")
    }
}

fn member(id: &str) -> Value {
    json!({ "membershipId": id, "email": format!("{id}@example.com"), "name": "Ada \u{2028} Lovelace", "avatarUrl": null,
        "role": "member", "status": "active", "createdAt": 1.5, "extra": true })
}

/// `decodeRemoteMembers` of [`member`].
fn decoded(id: &str) -> Value {
    json!({ "membershipId": id, "email": format!("{id}@example.com"), "name": "Ada \u{2028} Lovelace", "avatarUrl": null,
        "role": "member", "status": "active", "createdAt": 1.5 })
}

fn request_id(line: &str) -> String {
    let request: Value = serde_json::from_str(line.strip_prefix(MARKETPLACE_REQUEST_PREFIX).expect("a marketplace line")).unwrap();
    request["id"].as_str().unwrap().to_owned()
}

/// The protocol scenario; gives the transcript (output lines with the request ids replaced, then the log).
async fn protocol(kind: Kind) -> (Vec<String>, Vec<Value>) {
    let config = json!({ "startDelayMs": 400, "publishDelayMs": 40, "membersTimeoutMs": 400, "marketplaceTimeoutMs": 400 });
    let mut run = Run::start(kind, config, Variables::Child, None).await;
    let mut seen = Vec::new();
    // Before READY the child reads no command.
    run.parent.send(r#"{"type":"publish","machineToken":"too-early"}"#).await;
    let ready = run.parent.line(Duration::from_secs(60)).await;
    assert_eq!(
        ready,
        r#"CODEBOT_LOCAL_SERVER_READY {"serverId":"server-on-this-computer","serverName":"Design studio","apiUrl":"http://127.0.0.1:45123","fingerprint":"fingerprint-1","publicKey":"public-key-1","ownerMemberId":"owner-member-1"}"#,
        "{kind:?}"
    );
    seen.push(ready);
    run.logged(json!({ "event": "start", "child": true, "left": [], "userData": run.user_data() })).await;
    run.logged(json!({ "call": "configure", "serverName": "Design studio", "username": "owner", "password": SECRET })).await;

    // Lines that are no command are ignored; a member list nobody asked for goes to the host.
    for line in [
        "not json",
        "[1]",
        r#"{"type":"publish"}"#,
        r#"{"type":"PUBLISH","machineToken":"t"}"#,
        r#"{"type":"members"}"#,
        r#"{"type":"members","members":[{"bad":1}]}"#,
        r#"{"type":"marketplace","id":"x","bytes":null}"#,
        r#"{"type":"marketplace","id":7}"#,
    ] {
        run.parent.send(line).await;
    }
    run.parent.send(&json!({ "type": "members", "members": [member("m-1")] }).to_string()).await;
    run.logged(json!({ "call": "applyAccountDirectory", "members": [decoded("m-1")] })).await;

    // publish, publish, unpublish: one at a time, in order.
    run.parent.send(r#"{"type":"publish","machineToken":"token-1","extra":1}"#).await;
    run.parent.send(r#"{"type":"publish","machineToken":"token-2"}"#).await;
    run.parent.send(r#"{"type":"unpublish"}"#).await;
    run.logged(json!({ "call": "useHostCredential", "machineToken": null })).await;
    run.logged(json!({ "call": "reconnect" })).await;

    // Members: one request for two callers, members-unavailable, an answer, the time limit.
    run.trigger(json!({ "members": "m2" }));
    run.trigger(json!({ "members": "m3" }));
    seen.push(run.parent.line(Duration::from_secs(10)).await);
    run.parent.pump(Duration::from_millis(100)).await;
    assert!(run.parent.output.is_empty(), "{kind:?}: one request for both callers");
    run.parent.send(r#"{"type":"members-unavailable"}"#).await;
    let unavailable = "The desktop app did not read the account directory.";
    run.logged(json!({ "result": "members", "tag": "m2", "error": unavailable })).await;
    run.logged(json!({ "result": "members", "tag": "m3", "error": unavailable })).await;
    run.trigger(json!({ "members": "m4" }));
    seen.push(run.parent.line(Duration::from_secs(10)).await);
    run.parent.send(&json!({ "type": "members", "members": [member("m-2")] }).to_string()).await;
    run.logged(json!({ "result": "members", "tag": "m4", "ok": [decoded("m-2")] })).await;
    let asked = Instant::now();
    run.trigger(json!({ "members": "m5" }));
    seen.push(run.parent.line(Duration::from_secs(10)).await);
    run.logged(json!({ "result": "members", "tag": "m5", "error": unavailable })).await;
    assert!(asked.elapsed() >= Duration::from_millis(400), "{kind:?}: the members time limit");
    run.parent.send(r#"{"type":"members","members":[]}"#).await;
    run.logged(json!({ "call": "applyAccountDirectory", "members": [] })).await;

    // Marketplace.
    run.trigger(json!({ "marketplace": { "tag": "k1", "path": "/v1/skills/s1" } }));
    let line = run.parent.line(Duration::from_secs(10)).await;
    let id = request_id(&line);
    seen.push(line.replace(&id, "<id>"));
    run.parent.send(&json!({ "type": "marketplace", "id": "unknown", "value": 1 }).to_string()).await;
    run.parent.send(&json!({ "type": "marketplace", "id": id, "value": { "a": [1, 2.5, "\u{2029}"] } }).to_string()).await;
    run.logged(json!({ "result": "marketplace", "tag": "k1", "ok": { "a": [1, 2.5, "\u{2029}"] } })).await;
    run.trigger(json!({ "marketplace": { "tag": "k2", "path": "/v1/skills/s1/install", "method": "POST", "body": "{\"receiptId\":\"r-1\"}" } }));
    let line = run.parent.line(Duration::from_secs(10)).await;
    let id = request_id(&line);
    seen.push(line.replace(&id, "<id>"));
    run.parent.send(&json!({ "type": "marketplace", "id": id, "value": 1, "error": "Payment required." }).to_string()).await;
    run.logged(json!({ "result": "marketplace", "tag": "k2", "error": "Payment required." })).await;
    run.trigger(json!({ "marketplace": { "tag": "k3", "path": "/v1/skills/s1/content", "download": true } }));
    let line = run.parent.line(Duration::from_secs(10)).await;
    let id = request_id(&line);
    seen.push(line.replace(&id, "<id>"));
    run.parent.send(&json!({ "type": "marketplace", "id": id, "bytes": "AAEC/w==" }).to_string()).await;
    run.parent.send(&json!({ "type": "marketplace", "id": id, "bytes": "AA==" }).to_string()).await;
    run.logged(json!({ "result": "marketplace", "tag": "k3", "ok": "000102ff" })).await;
    run.trigger(json!({ "marketplace": { "tag": "k4", "path": "/v1/skills/s1/content", "download": true } }));
    let line = run.parent.line(Duration::from_secs(10)).await;
    let id = request_id(&line);
    seen.push(line.replace(&id, "<id>"));
    run.parent.send(&json!({ "type": "marketplace", "id": id, "value": "AAEC" }).to_string()).await;
    run.logged(json!({ "result": "marketplace", "tag": "k4", "error": "Request failed." })).await;
    run.trigger(json!({ "marketplace": { "tag": "k5", "path": "/v1/skills/s1", "method": "PUT" } }));
    run.logged(json!({ "result": "marketplace", "tag": "k5", "error": "Request failed." })).await;
    let asked = Instant::now();
    run.trigger(json!({ "marketplace": { "tag": "k6", "path": "/v1/skills/s2" } }));
    let line = run.parent.line(Duration::from_secs(10)).await;
    let id = request_id(&line);
    seen.push(line.replace(&id, "<id>"));
    run.logged(json!({ "result": "marketplace", "tag": "k6", "error": "Request failed." })).await;
    assert!(asked.elapsed() >= Duration::from_millis(400), "{kind:?}: the marketplace time limit");
    run.parent.send(&json!({ "type": "marketplace", "id": id, "value": "late" }).to_string()).await;

    // WORKING: 100 ms after the first event, only when the list changed.
    let agent = json!({ "id": "agent-1", "name": "Builder", "preview": "Working \u{2028} on it", "score": 1e21, "ratio": 0.1 });
    run.trigger(json!({ "working": [agent] }));
    let evented = Instant::now();
    run.trigger(json!({ "event": "event" }));
    run.trigger(json!({ "event": "event" }));
    let line = run.parent.line(Duration::from_secs(10)).await;
    assert!(evented.elapsed() >= Duration::from_millis(100), "{kind:?}: the working delay");
    assert_eq!(
        line,
        format!("{WORKING_PREFIX}[{{\"id\":\"agent-1\",\"name\":\"Builder\",\"preview\":\"Working \u{2028} on it\",\"score\":1e+21,\"ratio\":0.1}}]"),
        "{kind:?}"
    );
    seen.push(line);
    run.trigger(json!({ "event": "event" }));
    run.parent.pump(Duration::from_millis(400)).await;
    assert!(run.parent.output.is_empty(), "{kind:?}: no line for the same list");
    run.trigger(json!({ "working": [] }));
    run.trigger(json!({ "event": "other" }));
    run.parent.pump(Duration::from_millis(400)).await;
    assert!(run.parent.output.is_empty(), "{kind:?}: no line for another event");
    run.trigger(json!({ "event": "event" }));
    let line = run.parent.line(Duration::from_secs(10)).await;
    assert_eq!(line, format!("{WORKING_PREFIX}[]"));
    seen.push(line);

    // The end of the control input stops the child.
    let ended = Instant::now();
    run.parent.call(END_INPUT, json!({ "id": "child" })).await;
    let exit = run.parent.exited(Duration::from_secs(10)).await;
    assert_eq!((exit["code"].clone(), exit["signal"].clone()), (json!(0), Value::Null), "{kind:?}");
    assert!(ended.elapsed() < Duration::from_secs(3), "{kind:?}: the child stops at once");
    run.logged(json!({ "event": "exit", "code": 0 })).await;
    assert!(run.parent.output.is_empty(), "{kind:?}: {:?}", run.parent.output);
    let log = run.log().into_iter().map(|mut entry| {
        if entry.get("event") == Some(&json!("start")) {
            entry["userData"] = json!("<user data>");
        }
        entry
    });
    (seen, log.collect())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_protocol_with_the_desktop_app() {
    let mut transcripts = Vec::new();
    for kind in kinds() {
        transcripts.push((kind, protocol(kind).await));
    }
    let (_, (lines, log)) = &transcripts[0];
    assert_eq!(
        log.iter().filter_map(|entry| entry.get("call").and_then(Value::as_str)).collect::<Vec<_>>(),
        [
            "configure",
            "startLoopbackOnly",
            "applyAccountDirectory",
            "useHostCredential",
            "reconnect",
            "setAccountPrincipal",
            "syncRoutes",
            "publishLocalServer",
            "publishLocalServer.done",
            "useHostCredential",
            "reconnect",
            "setAccountPrincipal",
            "syncRoutes",
            "publishLocalServer",
            "publishLocalServer.done",
            "unpublishLocalServer",
            "useHostCredential",
            "setAccountPrincipal",
            "reconnect",
            "applyAccountDirectory",
        ]
    );
    assert_eq!(lines[1], MEMBERS_REQUEST);
    // Callers that wait for the same answer can log in either order: the logs are compared in order for the calls
    // and as sets for the rest.
    let calls = |log: &[Value]| log.iter().filter(|entry| entry.get("call").is_some()).cloned().collect::<Vec<_>>();
    let sorted = |log: &[Value]| {
        let mut entries: Vec<String> = log.iter().map(Value::to_string).collect();
        entries.sort();
        entries
    };
    for (kind, transcript) in &transcripts[1..] {
        assert_eq!(&transcript.0, lines, "{kind:?}: the output lines");
        assert_eq!(calls(&transcript.1), calls(log), "{kind:?}: the calls");
        assert_eq!(sorted(&transcript.1), sorted(log), "{kind:?}: the log");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sigterm_crash_and_failed_start() {
    for kind in kinds() {
        let mut run = Run::start(kind, json!({}), Variables::Child, None).await;
        run.parent.line(Duration::from_secs(60)).await;
        run.parent.call(KILL, json!({ "id": "child", "signal": "SIGTERM" })).await;
        let exit = run.parent.exited(Duration::from_secs(10)).await;
        assert_eq!((exit["code"].clone(), exit["signal"].clone()), (json!(0), Value::Null), "{kind:?}: SIGTERM");
        run.logged(json!({ "event": "exit", "code": 0 })).await;

        let mut run = Run::start(kind, json!({}), Variables::Child, None).await;
        run.parent.line(Duration::from_secs(60)).await;
        run.trigger(json!({ "exit": 3 }));
        let exit = run.parent.exited(Duration::from_secs(10)).await;
        assert_eq!(exit["code"], json!(3), "{kind:?}: a crash");

        let mut run = Run::start(kind, json!({ "identity": null }), Variables::Child, None).await;
        let exit = run.parent.exited(Duration::from_secs(60)).await;
        assert_eq!(exit["code"], json!(0), "{kind:?}: a failed start");
        assert!(run.parent.output.is_empty(), "{kind:?}: no READY");
        let error = "The local server has no identity or API address.";
        run.logged(json!({ "event": "error", "message": "CodeBot failed to start:", "error": error })).await;

        let mut run = Run::start(kind, json!({ "configured": true, "configureError": "Not again." }), Variables::Child, None).await;
        run.parent.line(Duration::from_secs(60)).await;
        assert!(!run.log().iter().any(|entry| entry.get("call") == Some(&json!("configure"))), "{kind:?}: configured");
        run.parent.call(END_INPUT, json!({ "id": "child" })).await;
        run.parent.exited(Duration::from_secs(10)).await;

        for variables in [Variables::None, Variables::Invalid] {
            let mut run = Run::start(kind, json!({}), variables, None).await;
            let exit = run.parent.exited(Duration::from_secs(60)).await;
            assert_eq!(exit["code"], json!(0), "{kind:?}: no child");
            run.logged(json!({ "event": "start", "child": false, "left": [] })).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_child_on_the_same_folder_stops() {
    let mut first = Run::start(Kind::Rust, json!({}), Variables::Child, None).await;
    first.parent.line(Duration::from_secs(60)).await;
    let folder = first.user_data();
    let mut second = Run::start(Kind::Rust, json!({}), Variables::Child, Some(&folder)).await;
    let exit = second.parent.exited(Duration::from_secs(30)).await;
    assert_eq!(exit["code"], json!(0));
    let message = "Another CodeBot uses this data folder. This start sends its request to that CodeBot and stops.";
    second.logged(json!({ "event": "warn", "message": message })).await;
    first.parent.call(END_INPUT, json!({ "id": "child" })).await;
    first.parent.exited(Duration::from_secs(10)).await;
}
