//! `services:models.measureServer` over real HTTP: a small server on 127.0.0.1 gives the answers of a model server, and
//! the readings, the failure texts, the headers sent and the parallel reads are checked. The same readings are compared
//! with the TypeScript reader in `src/main/rust-bridge/services-models.test.ts`.
use codebot_services::dispatch;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Clone, Default)]
struct Route {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
    delay_ms: u64,
    /// Send the body in chunks, with no `Content-Length`.
    chunked: bool,
    /// Take the request and never answer.
    silent: bool,
}

fn json_route(body: Value) -> Route {
    Route { status: 200, headers: vec![("Content-Type", "application/json".to_owned())], body: body.to_string().into_bytes(), ..Route::default() }
}

fn status_route(status: u16) -> Route {
    Route { status, ..Route::default() }
}

/// One request as the server saw it: the path and the headers (names in lower case).
#[derive(Clone, Debug)]
struct Seen {
    path: String,
    headers: HashMap<String, String>,
}

struct Server {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
    most_at_once: Arc<AtomicUsize>,
}

impl Server {
    fn start(routes: Vec<(&'static str, Route)>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        let routes: Arc<HashMap<&'static str, Route>> = Arc::new(routes.into_iter().collect());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let open = Arc::new(AtomicUsize::new(0));
        let most_at_once = Arc::new(AtomicUsize::new(0));
        let (seen_copy, most_copy) = (seen.clone(), most_at_once.clone());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (routes, seen, open, most) = (routes.clone(), seen_copy.clone(), open.clone(), most_copy.clone());
                thread::spawn(move || {
                    let now = open.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    answer(stream, &routes, &seen);
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Server { port, seen, most_at_once }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn requests(&self, path: &str) -> Vec<Seen> {
        self.seen.lock().expect("seen").iter().filter(|seen| seen.path == path).cloned().collect()
    }
}

fn answer(stream: TcpStream, routes: &HashMap<&'static str, Route>, seen: &Mutex<Vec<Seen>>) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let mut headers = HashMap::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            headers.insert(name.trim().to_lowercase(), value.trim().to_owned());
        }
    }
    seen.lock().expect("seen").push(Seen { path: path.clone(), headers });
    let route = routes.get(path.as_str()).cloned().unwrap_or_else(|| status_route(404));
    thread::sleep(Duration::from_millis(route.delay_ms));
    if route.silent {
        thread::sleep(Duration::from_secs(5));
        return;
    }
    let mut out = stream;
    let mut head = format!("HTTP/1.1 {} Answer\r\nConnection: close\r\n", route.status);
    for (name, value) in &route.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if route.chunked {
        head.push_str("Transfer-Encoding: chunked\r\n\r\n");
        let _ = out.write_all(head.as_bytes());
        for chunk in route.body.chunks(64 * 1024) {
            let _ = out.write_all(format!("{:x}\r\n", chunk.len()).as_bytes());
            let _ = out.write_all(chunk);
            let _ = out.write_all(b"\r\n");
        }
        let _ = out.write_all(b"0\r\n\r\n");
    } else {
        if !route.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("content-length")) {
            head.push_str(&format!("Content-Length: {}\r\n", route.body.len()));
        }
        head.push_str("\r\n");
        let _ = out.write_all(head.as_bytes());
        let _ = out.write_all(&route.body);
    }
    let _ = out.flush();
}

fn measure(base_url: &str, api_key: Option<&str>, gpu_status_url: Option<&str>, timeout_ms: u64) -> Value {
    let origin = url_origin(base_url);
    let credentials = api_key.map(|key| json!({ "origin": origin, "apiKey": key, "headers": [{ "name": "X-Team", "value": "blue" }] }));
    let params = json!({
        "target": { "baseUrl": base_url, "credentials": credentials, "gpuStatusUrl": gpu_status_url, "gpuCredentials": null },
        "options": { "timeoutMs": timeout_ms, "knownKind": null, "knownVersion": null },
    });
    dispatch::call("services:models.measureServer", &params).expect("measureServer")
}

fn url_origin(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split('/').next().unwrap_or_default();
    format!("http://{host}")
}

fn ollama_routes() -> Vec<(&'static str, Route)> {
    vec![
        ("/v1/models", json_route(json!({ "object": "list", "data": [{ "id": "llama3:8b", "object": "model" }] }))),
        ("/api/version", json_route(json!({ "version": "0.5.7" }))),
        ("/api/tags", json_route(json!({ "models": [{ "name": "llama3:8b" }] }))),
        ("/api/ps", json_route(json!({ "models": [{ "name": "llama3:8b", "size": 5000, "size_vram": 4000 }] }))),
    ]
}

#[test]
fn an_ollama_server_and_its_gpu_status_are_read_over_http() {
    let server = Server::start(ollama_routes());
    let gpu = Server::start(vec![(
        "/gpu",
        json_route(json!({ "gpus": [{ "index": 0, "name": "RTX", "utilization": 50, "memoryUsedMb": 1024, "memoryTotalMb": 8192 }] })),
    )]);
    let reading = measure(&server.url("/v1"), Some("sk-test"), Some(&gpu.url("/gpu")), 3000);
    assert_eq!(reading["error"], Value::Null, "{reading}");
    assert_eq!((reading["online"].clone(), reading["unauthorized"].clone()), (json!(true), json!(false)));
    assert_eq!((reading["kind"].clone(), reading["version"].clone()), (json!("ollama"), json!("0.5.7")));
    assert_eq!(reading["models"][0]["id"], "llama3:8b");
    assert_eq!(reading["modelMemoryBytes"], 4000);
    assert!(reading["responseMs"].is_u64());
    assert_eq!((reading["gpuFormat"].clone(), reading["gpus"][0]["name"].clone(), reading["gpuError"].clone()), (json!("json"), json!("RTX"), Value::Null));

    // The key and the saved headers go only to the origin of the server; the GPU address is another origin.
    let models = server.requests("/v1/models");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].headers.get("authorization").map(String::as_str), Some("Bearer sk-test"));
    assert_eq!(models[0].headers.get("x-team").map(String::as_str), Some("blue"));
    assert_eq!(models[0].headers.get("accept").map(String::as_str), Some("application/json"));
    let gpu_reads = gpu.requests("/gpu");
    assert_eq!(gpu_reads.len(), 1);
    assert!(!gpu_reads[0].headers.contains_key("authorization") && !gpu_reads[0].headers.contains_key("x-team"));
    assert_eq!(gpu_reads[0].headers.get("accept").map(String::as_str), Some("text/plain, application/json"));
}

#[test]
fn failures_give_the_typescript_texts() {
    let closed = TcpListener::bind("127.0.0.1:0").expect("bind");
    let closed_port = closed.local_addr().expect("address").port();
    drop(closed);
    let refused = measure(&format!("http://127.0.0.1:{closed_port}/v1"), None, None, 2000);
    assert_eq!(refused["error"], format!("The model server at 127.0.0.1:{closed_port} refused the connection. Start the model server on that machine."));
    assert_eq!((refused["online"].clone(), refused["unauthorized"].clone()), (json!(false), json!(false)));

    let error_of = |route: Route, key: Option<&str>, timeout_ms: u64| -> (String, Value) {
        let server = Server::start(vec![("/v1/models", route)]);
        let reading = measure(&server.url("/v1"), key, None, timeout_ms);
        let host = format!("127.0.0.1:{}", server.port);
        (reading["error"].as_str().unwrap_or("<none>").replace(&host, "HOST"), reading)
    };
    let redirect = Route { status: 302, headers: vec![("Location", "http://127.0.0.1:1/v1/models".to_owned())], ..Route::default() };
    assert_eq!(
        error_of(redirect, Some("sk"), 2000).0,
        "The model server at HOST sent a redirect. CodeBot does not follow a redirect, to keep the API key safe."
    );
    let (text, reading) = error_of(status_route(401), Some("sk"), 2000);
    assert_eq!((text.as_str(), reading["unauthorized"].clone()), ("The model server at HOST refused the API key. Check the key of this machine.", json!(true)));
    assert_eq!(error_of(status_route(403), None, 2000).0, "The model server at HOST needs an API key. Add the key of this machine.");
    assert_eq!(error_of(status_route(500), None, 2000).0, "The model server at HOST answered with the HTTP status 500.");
    assert_eq!(error_of(json_route(json!({ "models": [] })), None, 2000).0, "The model server at HOST sent no OpenAI-compatible model list.");
    let silent = Route { silent: true, ..Route::default() };
    assert_eq!(error_of(silent, None, 300).0, "The model server at HOST gave no answer in 0.3 seconds.");

    // The body limit of the model list is 1 MiB: a declared longer body, or more bytes read, is too large.
    let limit = 1024 * 1024;
    let declared = Route { status: 200, headers: vec![("Content-Length", (limit + 1).to_string())], body: vec![b' '; 16], ..Route::default() };
    assert_eq!(error_of(declared, None, 2000).0, "The answer of the model server at HOST is too large.");
    let streamed = Route { status: 200, body: vec![b' '; limit + 1], chunked: true, ..Route::default() };
    assert_eq!(error_of(streamed, None, 2000).0, "The answer of the model server at HOST is too large.");
    let mut exact = br#"{"data":[]}"#.to_vec();
    exact.resize(limit, b' ');
    let (text, reading) = error_of(Route { status: 200, body: exact, chunked: true, ..Route::default() }, None, 2000);
    assert_eq!((text.as_str(), reading["online"].clone()), ("<none>", json!(true)), "a body of exactly the limit is read");

    // A GPU address that fails does not stop the models reading.
    let server = Server::start(ollama_routes());
    let reading = measure(&server.url("/v1"), None, Some(&format!("http://127.0.0.1:{closed_port}/gpu")), 2000);
    assert_eq!(reading["online"], true);
    assert_eq!(reading["gpuError"], format!("The GPU status address 127.0.0.1:{closed_port} is not reachable."));
}

#[test]
fn the_kind_probes_run_at_the_same_time() {
    let slow = |route: Route| Route { delay_ms: 500, ..route };
    let server = Server::start(vec![
        ("/v1/models", json_route(json!({ "data": [{ "id": "served-model" }] }))),
        ("/api/version", slow(status_route(404))),
        ("/api/tags", slow(status_route(404))),
        ("/api/v0/models", slow(status_route(404))),
        ("/version", slow(status_route(404))),
        ("/metrics", status_route(404)),
    ]);
    let reading = measure(&server.url("/v1"), None, None, 3000);
    assert_eq!((reading["online"].clone(), reading["kind"].clone()), (json!(true), json!("openai")), "{reading}");
    assert!(server.most_at_once.load(Ordering::SeqCst) >= 4, "the four probes were read one after another");
}

#[test]
fn bad_params_are_refused() {
    let bad = |params: Value| dispatch::call("services:models.measureServer", &params).expect_err("refused").code;
    let options = json!({ "timeoutMs": 1000 });
    assert_eq!(bad(json!({ "options": options })), codebot_services::INVALID_PARAMS);
    assert_eq!(bad(json!({ "target": { "baseUrl": "http://127.0.0.1:1" }, "options": { "timeoutMs": -1 } })), codebot_services::INVALID_PARAMS);
    assert_eq!(bad(json!({ "target": { "baseUrl": "http://127.0.0.1:1", "credentials": "key" }, "options": options })), codebot_services::INVALID_PARAMS);
    let no_origin = json!({ "target": { "baseUrl": "http://127.0.0.1:1", "credentials": { "apiKey": "k" } }, "options": options });
    assert_eq!(bad(no_origin), codebot_services::INVALID_PARAMS);
    // A time-out too long for the clock is read as one day: the closed port still answers at once.
    let closed = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = closed.local_addr().expect("address").port();
    drop(closed);
    let long = json!({ "target": { "baseUrl": format!("http://127.0.0.1:{port}/v1") }, "options": { "timeoutMs": u64::MAX } });
    assert_eq!(dispatch::call("services:models.measureServer", &long).expect("reading")["online"], false);
    // A base URL that is not http(s) is a reading with an error, like in TypeScript.
    let reading = dispatch::call("services:models.measureServer", &json!({ "target": { "baseUrl": "ftp://x" }, "options": options })).expect("reading");
    assert_eq!(reading["online"], false);
}
