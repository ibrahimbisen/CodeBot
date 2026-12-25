use async_trait::async_trait;
use codebot_claude::agent::{AgentEvent, ClaudeAgentClient, ClaudeCli, ClaudeHost, CliSource, texts};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const LAUNCH_PATH: &str = "/obc-test/launch-path";
const OS_HOME: &str = "/obc-test/os-home";

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixture() -> Value {
    let text = std::fs::read_to_string(crate_dir().join("tests/fixtures/agent-client.json")).expect("fixture");
    serde_json::from_str(&text).expect("fixture json")
}

fn data_root() -> PathBuf {
    let obc = std::env::var("OBC").map(PathBuf::from).unwrap_or_else(|_| crate_dir().join("../../.."));
    obc.join("data/claude-client/rust")
}

struct Paths {
    probe: String,
    probe_dir: String,
    work: String,
    data: String,
}

struct Normalizer<'a> {
    paths: &'a Paths,
    ids: HashMap<String, String>,
    rids: HashMap<String, String>,
}

impl<'a> Normalizer<'a> {
    fn new(paths: &'a Paths) -> Self {
        Normalizer { paths, ids: HashMap::new(), rids: HashMap::new() }
    }

    fn text(&mut self, value: &str) -> String {
        let mut out = value
            .replace(&self.paths.probe, "$PROBE")
            .replace(&self.paths.probe_dir, "$PROBE_DIR")
            .replace(&self.paths.work, "$WORK")
            .replace(&self.paths.data, "$DATA")
            .replace(LAUNCH_PATH, "$LAUNCH_PATH")
            .replace(OS_HOME, "$OS_HOME");
        let uuid = Regex::new(r"(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap();
        let ids = &mut self.ids;
        out = uuid
            .replace_all(&out, |caps: &regex::Captures<'_>| {
                let key = caps[0].to_lowercase();
                let next = format!("<uuid:{}>", ids.len());
                ids.entry(key).or_insert(next).clone()
            })
            .into_owned();
        let rid = Regex::new(r#""request_id":"([^"]+)""#).unwrap();
        let rids = &mut self.rids;
        out = rid
            .replace_all(&out, |caps: &regex::Captures<'_>| {
                let next = format!("<rid:{}>", rids.len());
                let id = rids.entry(caps[1].to_string()).or_insert(next).clone();
                format!(r#""request_id":"{id}""#)
            })
            .into_owned();
        let iso = Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z").unwrap();
        iso.replace_all(&out, "<time>").into_owned()
    }

    fn value(&mut self, input: &Value) -> Value {
        match input {
            Value::String(text) => Value::String(self.text(text)),
            Value::Array(items) => Value::Array(items.iter().map(|item| self.value(item)).collect()),
            Value::Object(map) => {
                let mut out = Map::new();
                for (key, item) in map {
                    let item = match (key.as_str(), item) {
                        ("request_id", Value::String(id)) => {
                            let next = format!("<rid:{}>", self.rids.len());
                            json!(self.rids.entry(id.clone()).or_insert(next).clone())
                        }
                        _ => self.value(item),
                    };
                    out.insert(self.text(key), item);
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }
}

struct TestHost {
    process_env: std::sync::Mutex<Vec<(String, String)>>,
    config: String,
    manifests: Vec<(String, Value)>,
}

#[async_trait]
impl ClaudeHost for TestHost {
    fn agent_environment(&self) -> Option<Vec<(String, String)>> {
        Some(vec![("CLAUDE_CONFIG_DIR".into(), self.config.clone())])
    }
    fn process_environment(&self) -> Vec<(String, String)> {
        self.process_env.lock().unwrap().clone()
    }
    fn os_home(&self) -> PathBuf {
        PathBuf::from(OS_HOME)
    }
    async fn agent_launch_path(&self) -> Option<String> {
        Some(LAUNCH_PATH.to_string())
    }
    fn sdk_mcp_servers(&self, _thread_id: &str, _channel_tools: bool) -> Vec<(String, Value)> {
        self.manifests.clone()
    }
}

fn substitute(value: &Value, work: &str, thread: Option<&str>) -> Value {
    match value {
        Value::String(text) => {
            let replaced = text.replace("$WORK", work);
            if replaced == "$thread" { thread.map_or(Value::Null, |t| json!(t)) } else { json!(replaced) }
        }
        Value::Array(items) => Value::Array(items.iter().map(|item| substitute(item, work, thread)).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), substitute(v, work, thread))).collect()),
        other => other.clone(),
    }
}

fn event_value(event: AgentEvent) -> Value {
    match event {
        AgentEvent::Notification { method, params } => json!({"notification": method, "params": params}),
        AgentEvent::Request { id, method, params } => json!({"request": method, "id": id, "params": params}),
        AgentEvent::RequestCancelled { id } => json!({"cancelled": id}),
        AgentEvent::Diagnostic { message } => json!({"diagnostic": message}),
        AgentEvent::Exit { message } => json!({"exit": message}),
    }
}

fn drain(rx: &mut mpsc::UnboundedReceiver<AgentEvent>, events: &mut Vec<Value>) {
    while let Ok(event) = rx.try_recv() {
        events.push(event_value(event));
    }
}

/// A scenario takes about 6 s on a CI Mac (2.5 s here), one step of it has been seen to pass 10 s there; this only bounds a hang.
const WAIT_LIMIT: Duration = Duration::from_secs(60);

async fn wait_for(rx: &mut mpsc::UnboundedReceiver<AgentEvent>, events: &mut Vec<Value>, check: impl Fn(&[Value]) -> bool, label: &str) {
    let started = Instant::now();
    loop {
        drain(rx, events);
        if check(events) {
            return;
        }
        assert!(started.elapsed() < WAIT_LIMIT, "timed out waiting for {label}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn read_wire(file: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut processes: Vec<Value> = Vec::new();
    for line in text.lines().filter(|line| !line.is_empty()) {
        let entry: Value = serde_json::from_str(line).expect("wire line");
        if let Some(argv) = entry.get("argv") {
            processes.push(json!({"argv": argv, "env": {}, "in": []}));
        }
        let Some(current) = processes.last_mut() else { continue };
        if let Some(env) = entry.get("env").and_then(Value::as_object) {
            let mut keys: Vec<&String> = env.keys().filter(|key| !key.starts_with("CLAUDE_PROBE_") && !key.starts_with("__CF_")).collect();
            keys.sort();
            let sorted: Map<String, Value> = keys.into_iter().map(|key| (key.clone(), env[key].clone())).collect();
            current["env"] = Value::Object(sorted);
        }
        if let Some(input) = entry.get("in").and_then(Value::as_str) {
            current["in"].as_array_mut().unwrap().push(serde_json::from_str(input).unwrap_or(json!(input)));
        }
        if let Some(mismatch) = entry.get("mismatch") {
            current["mismatch"] = mismatch.clone();
        }
        if let Some(end) = entry.get("end") {
            current["end"] = end.clone();
        }
    }
    processes
}

fn diff_lists(label: &str, expected: &Value, actual: &Value) -> Option<String> {
    if expected == actual {
        return None;
    }
    let (Some(e), Some(a)) = (expected.as_array(), actual.as_array()) else {
        return Some(format!("{label}: expected {expected}\nactual {actual}"));
    };
    for index in 0..e.len().max(a.len()) {
        if e.get(index) != a.get(index) {
            return Some(format!(
                "{label}[{index}] differs\nexpected: {}\nactual:   {}",
                e.get(index).map_or("<none>".into(), Value::to_string),
                a.get(index).map_or("<none>".into(), Value::to_string)
            ));
        }
    }
    None
}

async fn run_scenario(scenario: &Value) -> Vec<String> {
    let name = scenario["name"].as_str().unwrap();
    let root = data_root();
    let data = root.join(name);
    let _ = std::fs::remove_dir_all(&data);
    let home = data.join("home");
    let config = home.join(".claude");
    let work = data.join("work");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(work.join(name)).unwrap();
    std::fs::create_dir_all(data.join("tmp")).unwrap();
    let probe = env!("CARGO_BIN_EXE_claude-probe").to_string();
    let paths = Paths {
        probe_dir: Path::new(&probe).parent().unwrap().to_string_lossy().into_owned(),
        probe,
        work: work.to_string_lossy().into_owned(),
        data: data.to_string_lossy().into_owned(),
    };
    let wire_file = data.join(format!("{name}.wire.jsonl"));
    let trace = crate_dir().join(scenario["trace"].as_str().unwrap());
    let process_env: Vec<(String, String)> = vec![
        ("HOME".into(), home.to_string_lossy().into_owned()),
        ("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into()),
        ("SHELL".into(), "/bin/sh".into()),
        ("TMPDIR".into(), data.join("tmp").to_string_lossy().into_owned()),
        ("CLAUDE_CONFIG_DIR".into(), config.to_string_lossy().into_owned()),
        ("LANG".into(), "en_US.UTF-8".into()),
        ("NoDefaultCurrentDirectoryInExePath".into(), "1".into()),
        ("CLAUDE_PROBE_FAKE".into(), trace.to_string_lossy().into_owned()),
        ("CLAUDE_PROBE_SEGMENT".into(), "0".into()),
        ("CLAUDE_PROBE_RECORD".into(), wire_file.to_string_lossy().into_owned()),
    ];
    let recorded_init = scenario["wire"][0]["in"][0]["request"].clone();
    let manifests: Vec<(String, Value)> = recorded_init["sdkMcpServerManifests"]
        .as_object()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let host = Arc::new(TestHost { process_env: std::sync::Mutex::new(process_env), config: config.to_string_lossy().into_owned(), manifests });
    let cli = ClaudeCli { executable: paths.probe.clone(), version: "2.1.336".into(), source: CliSource::System, ..ClaudeCli::default() };
    let (mut client, mut rx) = ClaudeAgentClient::new(host.clone(), cli.clone());
    client.start();
    let mut events: Vec<Value> = Vec::new();
    let mut results: Vec<Value> = Vec::new();
    let mut thread: Option<String> = None;
    let mut requests: Vec<(String, String, bool)> = Vec::new();
    let mut last_request = 0;
    for step in scenario["steps"].as_array().unwrap() {
        if let Some(segment) = step["segment"].as_u64() {
            let mut env = host.process_env.lock().unwrap();
            env.retain(|(name, _)| name != "CLAUDE_PROBE_SEGMENT");
            env.push(("CLAUDE_PROBE_SEGMENT".into(), segment.to_string()));
        }
        if let Some(method) = step["request"].as_str() {
            drain(&mut rx, &mut events);
            last_request = events.len();
            events.push(json!({"step": method}));
            let params = substitute(&step["params"], &paths.work, thread.as_deref());
            match client.request(method, params, None).await {
                Ok(result) => {
                    if method == "thread/start" {
                        thread = result["thread"]["id"].as_str().map(str::to_string);
                    }
                    results.push(json!({"request": method, "result": result}));
                }
                Err(error) => results.push(json!({"request": method, "error": error.to_string()})),
            }
            drain(&mut rx, &mut events);
        }
        if let Some(method) = step["wait"].as_str() {
            let before = events[..last_request].iter().filter(|e| e["notification"] == method).count();
            let seen = step["count"].as_u64().map_or(before + 1, |n| n as usize);
            wait_for(&mut rx, &mut events, |events| events.iter().filter(|e| e["notification"] == method).count() >= seen, method).await;
        }
        if let Some(method) = step["waitRequest"].as_str() {
            loop {
                drain(&mut rx, &mut events);
                for event in &events {
                    if let (Some(m), Some(id)) = (event["request"].as_str(), event["id"].as_str())
                        && !requests.iter().any(|(rid, _, _)| rid == id)
                    {
                        requests.push((id.to_string(), m.to_string(), false));
                    }
                }
                if requests.iter().any(|(_, m, answered)| m == method && !answered) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        if let Some(index) = step["respond"].as_u64() {
            let (id, _, answered) = &mut requests[index as usize];
            *answered = true;
            drain(&mut rx, &mut events);
            events.push(json!({"step": "respond", "id": id}));
            match step["error"].as_str() {
                Some(error) => client.respond_error(id, -32000, error),
                None => client.respond(id, step["result"].clone()),
            }
        }
        if let Some(ms) = step["settle"].as_u64() {
            let until = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < until {
                drain(&mut rx, &mut events);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        if step["stop"] == json!(true) {
            drain(&mut rx, &mut events);
            events.push(json!({"step": "stop"}));
            client.stop().await;
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until && !std::fs::read_to_string(&wire_file).unwrap_or_default().contains("\"end\"") {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            drain(&mut rx, &mut events);
        }
        if step["relaunch"] == json!(true) {
            drain(&mut rx, &mut events);
            events.push(json!({"step": "relaunch"}));
            client.stop().await;
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until && !std::fs::read_to_string(&wire_file).unwrap_or_default().contains("\"end\"") {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            drain(&mut rx, &mut events);
            (client, rx) = ClaudeAgentClient::new(host.clone(), cli.clone());
            client.start();
        }
    }
    let mut normalize = Normalizer::new(&paths);
    let results = normalize.value(&Value::Array(results));
    let events = normalize.value(&Value::Array(events));
    let mut wire = Normalizer::new(&paths).value(&Value::Array(read_wire(&wire_file)));
    drop_external_hook(&mut wire);
    drop_command_time(&mut wire);
    let expected_wire = Normalizer::new(&paths).value(&scenario["wire"]);
    let _ = std::fs::write(
        data.join("actual.json"),
        serde_json::to_string_pretty(&json!({"results": results, "events": events, "wire": wire})).unwrap_or_default(),
    );
    let mut failures = Vec::new();
    failures.extend(diff_lists(&format!("{name} results"), &scenario["results"], &results));
    failures.extend(diff_lists(&format!("{name} events"), &scenario["events"], &events));
    let expected_wire = expected_wire.as_array().cloned().unwrap_or_default();
    let actual_wire = wire.as_array().cloned().unwrap_or_default();
    if expected_wire.len() != actual_wire.len() {
        failures.push(format!("{name} wire: {} processes, expected {}", actual_wire.len(), expected_wire.len()));
    }
    for (index, (expected, actual)) in expected_wire.iter().zip(actual_wire.iter()).enumerate() {
        for key in ["argv", "in"] {
            failures.extend(diff_lists(&format!("{name} wire[{index}].{key}"), &expected[key], &actual[key]));
        }
        if expected["env"] != actual["env"] {
            failures.push(format!("{name} wire[{index}].env differs\nexpected: {}\nactual:   {}", expected["env"], actual["env"]));
        }
        for key in ["mismatch", "end"] {
            if expected.get(key) != actual.get(key) {
                failures.push(format!("{name} wire[{index}].{key}: expected {:?}, actual {:?}", expected.get(key), actual.get(key)));
            }
        }
    }
    failures
}

/// The host adds a PreToolUse hook that the TypeScript client did not have (it sends the calls of other servers to the host
/// one by one). The recorded wire has no such hook, so the compare leaves it out.
fn drop_external_hook(wire: &mut Value) {
    let Some(processes) = wire.as_array_mut() else { return };
    for process in processes {
        let Some(lines) = process.get_mut("in").and_then(Value::as_array_mut) else { continue };
        for line in lines {
            let Some(request) = line.get_mut("request").and_then(Value::as_object_mut) else { continue };
            let Some(hooks) = request.get_mut("hooks").and_then(Value::as_object_mut) else { continue };
            if let Some(Value::Array(entries)) = hooks.get_mut("PreToolUse") {
                entries.retain(|entry| entry["hookCallbackIds"] != json!(["codebot_external"]));
                if entries.is_empty() {
                    hooks.remove("PreToolUse");
                }
            }
            if hooks.is_empty() {
                request.remove("hooks");
            }
        }
    }
}

/// The host lifts the time limit of background commands (`command_time`): variables in the environment and in the flag
/// settings, a PreToolUse hook and a sentence in the instructions. The recorded TypeScript client had none of them.
fn drop_command_time(wire: &mut Value) {
    const VARIABLES: [&str; 3] = ["BASH_DEFAULT_TIMEOUT_MS", "BASH_MAX_TIMEOUT_MS", "CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP"];
    let drop_variables = |env: &mut Value| {
        if let Some(env) = env.as_object_mut() {
            for name in VARIABLES {
                env.remove(name);
            }
        }
    };
    let Some(processes) = wire.as_array_mut() else { return };
    for process in processes {
        drop_variables(&mut process["env"]);
        if let Some(argv) = process.get_mut("argv").and_then(Value::as_array_mut) {
            let mut index = 0;
            while index < argv.len() {
                let flag = argv[index].as_str().unwrap_or("");
                let inline = flag.strip_prefix("--settings=").map(str::to_string);
                let next = flag == "--settings";
                let at = if next { index + 1 } else { index };
                let text = inline.or_else(|| if next { argv.get(at).and_then(Value::as_str).map(str::to_string) } else { None });
                index += 1;
                let Some(Ok(mut settings)) = text.map(|text| serde_json::from_str::<Value>(&text)) else { continue };
                drop_variables(&mut settings["env"]);
                if settings["env"].as_object().is_some_and(Map::is_empty) {
                    settings.as_object_mut().unwrap().remove("env");
                }
                let empty = settings.as_object().is_some_and(Map::is_empty);
                if next {
                    if empty {
                        argv.drain(at - 1..=at);
                        index -= 1;
                    } else {
                        argv[at] = json!(settings.to_string());
                    }
                } else if empty {
                    argv.remove(at);
                    index -= 1;
                } else {
                    argv[at] = json!(format!("--settings={settings}"));
                }
            }
        }
        let Some(lines) = process.get_mut("in").and_then(Value::as_array_mut) else { continue };
        for line in lines {
            let Some(request) = line.get_mut("request").and_then(Value::as_object_mut) else { continue };
            if let Some(Value::String(text)) = request.get_mut("appendSystemPrompt") {
                if let Some(at) = text.find("Command time limits in this app") {
                    text.truncate(at);
                    text.truncate(text.trim_end_matches('\n').len());
                }
                if text.is_empty() {
                    request.remove("appendSystemPrompt");
                }
            }
            if let Some(hooks) = request.get_mut("hooks").and_then(Value::as_object_mut) {
                if let Some(Value::Array(entries)) = hooks.get_mut("PreToolUse") {
                    entries.retain(|entry| entry["hookCallbackIds"] != json!(["codebot_command_time"]));
                    if entries.is_empty() {
                        hooks.remove("PreToolUse");
                    }
                }
                if hooks.is_empty() {
                    request.remove("hooks");
                }
            }
        }
    }
}

#[test]
fn texts_match_the_typescript_source_texts() {
    let fixture = fixture();
    for (key, text) in fixture["texts"].as_object().unwrap() {
        let ours = texts::SOURCE_TEXTS.iter().find(|(k, _)| k == key).map(|(_, t)| *t);
        assert_eq!(ours, text.as_str(), "text {key}");
    }
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replays_the_typescript_client_against_the_fake_cli() {
    let fixture = fixture();
    let only = std::env::var("AGENT_CLIENT_SCENARIO").ok();
    let mut failures = Vec::new();
    for scenario in fixture["scenarios"].as_array().unwrap() {
        if only.as_deref().is_some_and(|only| scenario["name"] != only) {
            continue;
        }
        failures.extend(run_scenario(scenario).await);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
