//! The Kimi account readers (`codebot_providers::kimi`) against the TypeScript ones: `kimi-account.cases.json`
//! (recorded by `tests/ts/record-kimi-account.ts`: real files, a scripted fetch) and `kimi-node-fetch.json` (Node's
//! fetch against a local server, `tests/ts/record-node-fetch.mjs`), replayed here against the same files and a Rust
//! server with the same routes.
use codebot_providers::kimi::{self, Env, FetchHttp, HttpReply, KimiHttp, Refusal, SavedSignIn};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("fixture json")
}

struct TempHome(PathBuf);

impl TempHome {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!("kimi-account-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("temp home");
        Self(path)
    }

    fn text(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }

    fn write(&self, files: &Value) {
        for (path, content) in files.as_object().into_iter().flatten() {
            let target = self.0.join(path);
            std::fs::create_dir_all(target.parent().expect("parent")).expect("folder");
            std::fs::write(target, content.as_str().expect("file text")).expect("write");
        }
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The fetch stub of the recorder: a scripted answer per address, `fetch failed` for any other address.
struct Scripted {
    responses: Map<String, Value>,
    calls: Mutex<Vec<Value>>,
}

impl KimiHttp for Scripted {
    fn get(&self, url: &str, bearer: &str, _timeout: Duration, read_body: fn(u16) -> bool) -> Result<HttpReply, String> {
        self.calls.lock().unwrap().push(json!({
            "url": url,
            "authorization": format!("Bearer {bearer}"),
            "accept": "application/json",
            "redirect": "error",
        }));
        let Some(reply) = self.responses.get(url) else { return Err(kimi::FETCH_FAILED.into()) };
        if let Some(text) = reply.get("throws").and_then(Value::as_str) {
            return Err(text.into());
        }
        let status = reply["status"].as_u64().expect("status") as u16;
        let body = reply.get("body").and_then(Value::as_str).unwrap_or("").as_bytes().to_vec();
        Ok(HttpReply { status, body: Ok(if read_body(status) { body } else { Vec::new() }) })
    }
}

/// Every number as a double, the way JavaScript has it (the recorder writes `4102444800`, Rust may write `4102444800.0`).
fn numbers_as_doubles(value: Value) -> Value {
    match value {
        Value::Number(n) => n.as_f64().and_then(serde_json::Number::from_f64).map_or(Value::Null, Value::Number),
        Value::Array(items) => Value::Array(items.into_iter().map(numbers_as_doubles).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, numbers_as_doubles(v))).collect()),
        other => other,
    }
}

fn sign_in_json(sign_in: Option<SavedSignIn>, home: &str) -> Value {
    sign_in.map_or(Value::Null, |s| {
        json!({
            "managed": s.managed,
            "path": s.path.replace(home, "<home>").replace('\\', "/"),
            "apiUrl": s.api_url,
            "accessToken": s.access_token,
            "refreshToken": s.refresh_token,
            "expiresAt": s.expires_at,
        })
    })
}

#[test]
fn readers_match_ts() {
    let cases = fixture("kimi-account.cases.json");
    let mut checked = 0;
    for case in cases["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let home = TempHome::new();
        let home_text = home.text();
        home.write(&case["files"]);
        let env: Env = case["env"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.as_str().expect("env text").replace("<home>", &home_text)))
            .collect();
        let http = Scripted { responses: case["responses"].as_object().cloned().unwrap_or_default(), calls: Mutex::default() };
        for (index, step) in case["steps"].as_array().expect("steps").iter().enumerate() {
            http.calls.lock().unwrap().clear();
            let python = step["python"].as_bool().unwrap_or(true);
            let result = match step["op"].as_str().expect("op") {
                "usage" => match kimi::read_kimi_usage(python, &env, &home_text, &http) {
                    Ok(value) => json!({"ok": value}),
                    Err(text) => json!({"error": text}),
                },
                "signIn" => sign_in_json(kimi::read_saved_sign_in(python, &env, &home_text), &home_text),
                "version" => json!(kimi::saved_sign_in_version(python, &env, &home_text)),
                "after" => match kimi::refused_after_empty_answer(step["model"].as_str(), &env, &home_text, &http) {
                    Some(Refusal::Turn) => json!("turn"),
                    Some(Refusal::Lasting) => json!("lasting"),
                    None => Value::Null,
                },
                "start" => json!(kimi::refused_at_start(&env, &home_text)),
                "region" => json!(kimi::kimi_python_saved_region_env(&env, &home_text).into_iter().collect::<HashMap<_, _>>()),
                "write" => {
                    home.write(&step["files"]);
                    Value::Null
                }
                other => panic!("unknown op {other}"),
            };
            assert_eq!(numbers_as_doubles(result), numbers_as_doubles(step["result"].clone()), "{name}: step {index} result");
            assert_eq!(Value::Array(http.calls.lock().unwrap().clone()), step["calls"], "{name}: step {index} requests");
            checked += 1;
        }
    }
    assert!(checked > 90, "only {checked} steps");
}

#[test]
fn python_cli_versions_match_ts() {
    for case in fixture("kimi-account.cases.json")["python"].as_array().expect("python") {
        let version = case["version"].as_str().expect("version");
        assert_eq!(kimi::is_python_kimi_cli(version), case["python"].as_bool().expect("python"), "{version:?}");
    }
}

#[test]
fn rate_limit_mapping_keeps_the_ts_key_order() {
    let value = kimi::kimi_rate_limits(&json!({
        "usages": {"limit_7d": {"used_ratio": 0.5}, "limit_month_total": {"used_ratio": 0.75, "reset_time": "2026-12-31T00:00:00Z"}}
    }));
    assert_eq!(
        serde_json::to_string(&value).unwrap(),
        r#"{"rateLimits":{"limitId":"kimi","primary":null,"secondary":{"usedPercent":75,"windowDurationMins":43200,"resetsAt":1798675200}},"tertiary":{"usedPercent":50,"windowDurationMins":10080,"resetsAt":null},"rateLimitsByLimitId":null}"#
    );
}

fn respond(stream: &mut TcpStream, status: &str, headers: &[(&str, String)], body: &[u8]) {
    let mut head = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

/// The routes of `record-node-fetch.mjs`.
fn route(mut stream: TcpStream) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let header = |name: &str| {
        head.lines().skip(1).find_map(|line| line.split_once(':').filter(|(key, _)| key.trim().eq_ignore_ascii_case(name)).map(|(_, value)| value.trim().to_owned()))
    };
    let bom = [0xef, 0xbb, 0xbf];
    match path.as_str() {
        "/ok" => {
            let body = json!({"authorization": header("authorization"), "accept": header("accept"), "agent": header("user-agent")});
            respond(&mut stream, "200 OK", &[("Content-Type", "application/json".into())], body.to_string().as_bytes());
        }
        "/bom" => respond(&mut stream, "200 OK", &[], &[&bom[..], br#"{"a":1}"#].concat()),
        "/double-bom" => respond(&mut stream, "200 OK", &[], &[&bom[..], &bom[..], br#"{"a":1}"#].concat()),
        "/empty" => respond(&mut stream, "200 OK", &[], b""),
        "/spaces" => respond(&mut stream, "200 OK", &[], b" \n\t "),
        "/latin1" => respond(&mut stream, "200 OK", &[], &[0x22, 0xe9, 0x22]),
        "/status-500" => respond(&mut stream, "500 Internal Server Error", &[], b"broken"),
        "/status-401" => respond(&mut stream, "401 Unauthorized", &[], b""),
        "/redirect" => respond(&mut stream, "302 Found", &[("Location", "/ok".into())], b""),
        "/redirect-no-location" => respond(&mut stream, "307 Temporary Redirect", &[], b""),
        "/redirect-301" => respond(&mut stream, "301 Moved Permanently", &[("Location", "https://example.invalid/".into())], b""),
        "/not-modified" => {
            let _ = stream.write_all(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n");
        }
        "/multiple-choices" => respond(&mut stream, "300 Multiple Choices", &[("Location", "/ok".into())], b"{}"),
        "/slow-head" => {
            std::thread::sleep(Duration::from_millis(1_500));
            respond(&mut stream, "200 OK", &[], b"{}");
        }
        "/slow-body" => {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 20\r\n\r\n{\"a\":");
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(1_500));
            let _ = stream.write_all(b"1             }");
        }
        "/cut-body" => {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 100\r\n\r\n{\"a\":");
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(50));
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        _ => respond(&mut stream, "404 Not Found", &[], b""),
    }
}

#[test]
fn fetch_matches_node() {
    let recorded = fixture("kimi-node-fetch.json");
    let listener = TcpListener::bind("127.0.0.1:0").expect("listen");
    let port = listener.local_addr().expect("address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || route(stream));
        }
    });
    let closed_port = {
        let closed = TcpListener::bind("127.0.0.1:0").expect("listen");
        closed.local_addr().expect("address").port()
    };
    let timeout = Duration::from_millis(recorded["timeoutMs"].as_u64().expect("timeout"));
    let cases = recorded["cases"].as_array().expect("cases");
    std::thread::scope(|scope| {
        let runs: Vec<_> = cases
            .iter()
            .filter(|case| !(cfg!(windows) && case["path"] == "closed"))
            .map(|case| {
                scope.spawn(move || {
                    let path = case["path"].as_str().expect("path");
                    let url = if path == "closed" { format!("http://127.0.0.1:{closed_port}/") } else { format!("http://127.0.0.1:{port}{path}") };
                    let read: fn(u16) -> bool = if case["readBody"].as_bool() == Some(true) { |_| true } else { |_| false };
                    (case, FetchHttp.get(&url, "tok-node", timeout, read))
                })
            })
            .collect();
        for run in runs {
            let (case, got) = run.join().expect("request thread");
            let label = format!("{} read={}", case["path"], case["readBody"]);
            if let Some(error) = case.get("error") {
                assert_eq!(got.as_ref().err().map(String::as_str), error["message"].as_str(), "{label}");
                continue;
            }
            let reply = got.unwrap_or_else(|error| panic!("{label}: {error}"));
            assert_eq!(Some(u64::from(reply.status)), case["status"].as_u64(), "{label}");
            if case["readBody"].as_bool() != Some(true) {
                continue;
            }
            let parsed = reply.body.and_then(|body| kimi::response_json(&body));
            match (case.get("json"), case.get("bodyError")) {
                (Some(expected), _) => assert_eq!(parsed.as_ref().ok(), Some(expected), "{label}"),
                (None, Some(error)) => assert_eq!(parsed.as_ref().err().map(String::as_str), error["message"].as_str(), "{label}"),
                (None, None) => panic!("{label}: the recording has no body result"),
            }
        }
    });
}
