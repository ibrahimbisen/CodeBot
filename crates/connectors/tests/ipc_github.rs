mod common;

use bytes::Bytes;
use codebot_bridge::server::Registry;
use codebot_connectors::effects::Pending;
use codebot_connectors::github::http::{Http, HttpError, HttpRequest, HttpResponse};
use codebot_connectors::github::{GitHubConnector, GitHubParts};
use codebot_connectors::{Connectors, ConnectorsConfig};
use codebot_services::connectors::GitHubAppConfig;
use common::{Client, FakeEffects, scoped, use_test_keys};
use http_body_util::{BodyExt, Full};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

type Answers = VecDeque<Result<(u16, Value), HttpError>>;
/// What the fake GitHub MCP server saw: the `Authorization` and session headers and the body.
type Seen = (Option<String>, Option<String>, Value);

#[derive(Default)]
struct FakeHttp {
    routes: Mutex<HashMap<String, Answers>>,
    requests: Mutex<Vec<HttpRequest>>,
}

impl FakeHttp {
    fn answer(&self, method: &str, url: &str, answers: Vec<Result<(u16, Value), HttpError>>) {
        self.routes.lock().unwrap().insert(format!("{method} {url}"), answers.into());
    }

    fn sent(&self, method: &str, url: &str) -> Vec<HttpRequest> {
        self.requests.lock().unwrap().iter().filter(|request| request.method == method && request.url == url).cloned().collect()
    }
}

impl Http for FakeHttp {
    fn send(&self, request: HttpRequest, _cancel: CancellationToken) -> Pending<Result<HttpResponse, HttpError>> {
        let key = format!("{} {}", request.method, request.url);
        self.requests.lock().unwrap().push(request);
        let answer = {
            let mut routes = self.routes.lock().unwrap();
            match routes.get_mut(&key) {
                Some(queue) if queue.len() > 1 => queue.pop_front(),
                Some(queue) => queue.front().cloned(),
                None => None,
            }
        };
        Box::pin(async move {
            match answer {
                Some(Ok((status, body))) => Ok(HttpResponse { status, body: body.to_string().into_bytes() }),
                Some(Err(error)) => Err(error),
                None => Err(HttpError::Failed(format!("no route for {key}"))),
            }
        })
    }
}

#[derive(Default)]
struct Upstream {
    seen: Mutex<Vec<Seen>>,
}

fn sse(message: &Value) -> hyper::Response<Full<Bytes>> {
    hyper::Response::builder()
        .header("content-type", "text/event-stream")
        .body(Full::new(Bytes::from(format!(": hello\n\nevent: message\ndata: {message}\n\n"))))
        .unwrap()
}

fn plain(message: &Value) -> hyper::Response<Full<Bytes>> {
    hyper::Response::builder().header("content-type", "application/json").header("mcp-session-id", "session-1").body(Full::new(Bytes::from(message.to_string()))).unwrap()
}

async fn upstream_answer(upstream: Arc<Upstream>, request: hyper::Request<hyper::body::Incoming>) -> Result<hyper::Response<Full<Bytes>>, Infallible> {
    let header = |name: &str| request.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_owned);
    let (auth, session) = (header("authorization"), header("mcp-session-id"));
    let body = request.into_body().collect().await.unwrap().to_bytes();
    let message: Value = serde_json::from_slice(&body).unwrap();
    upstream.seen.lock().unwrap().push((auth, session, message.clone()));
    let id = message["id"].clone();
    let method = message["method"].as_str().unwrap_or_default().to_owned();
    let response = match method.as_str() {
        "initialize" => plain(&json!({ "jsonrpc": "2.0", "id": id, "result": {
            "protocolVersion": "2025-06-18",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "gh", "version": "1" },
            "instructions": "Use GitHub tools.",
        } })),
        "notifications/initialized" => hyper::Response::builder().status(202).body(Full::new(Bytes::new())).unwrap(),
        "tools/list" => sse(&json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": [
            { "name": "get_file", "inputSchema": { "type": "object" } },
            { "name": "ui_only", "inputSchema": { "type": "object" }, "_meta": { "ui": { "visibility": ["app"] } } },
        ] } })),
        "tools/call" if message["params"]["name"] == "big" => {
            sse(&json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [{ "type": "text", "text": "a".repeat(50_000) }] } }))
        }
        "tools/call" if message["params"]["name"] == "broken" => {
            plain(&json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32602, "message": "bad arguments" } }))
        }
        "tools/call" => sse(&json!({ "jsonrpc": "2.0", "id": id, "result": {
            "isError": true,
            "content": [{ "type": "text", "text": "failed to get file: GET https://api.github.com/repos/octo/missing: 404 Not Found []" }],
        } })),
        _ => plain(&json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "Method not found" } })),
    };
    Ok(response)
}

async fn start_upstream() -> (String, Arc<Upstream>) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let upstream = Arc::new(Upstream::default());
    let shared = Arc::clone(&upstream);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { return };
            let upstream = Arc::clone(&shared);
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request| upstream_answer(Arc::clone(&upstream), request));
                let _ = hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(stream), service).await;
            });
        }
    });
    (format!("http://127.0.0.1:{port}/mcp/"), upstream)
}

const ALL_EVENTS: [&str; 5] = ["issues", "issue_comment", "pull_request", "pull_request_review", "check_suite"];

fn script_sign_in(http: &FakeHttp) {
    http.answer(
        "POST",
        "https://github.com/login/device/code",
        vec![Ok((200, json!({ "device_code": "device-1", "user_code": "ABCD-1234", "verification_uri": "https://github.com/login/device", "expires_in": 900, "interval": 1 })))],
    );
    http.answer(
        "POST",
        "https://github.com/login/oauth/access_token",
        vec![
            Ok((200, json!({ "error": "authorization_pending" }))),
            Ok((200, json!({ "access_token": "ghu_mock_access_token_0001", "expires_in": 28_800, "refresh_token": "ghr_mock_refresh_token_0001", "refresh_token_expires_in": 15_552_000 }))),
        ],
    );
    http.answer("GET", "https://api.github.com/user", vec![Ok((200, json!({ "login": "octo", "id": 42, "avatar_url": "https://avatars.test/octo" })))]);
}

async fn start(folder: &Path, http: Arc<FakeHttp>, upstream_url: String) -> (Arc<Connectors>, Arc<FakeEffects>, Client) {
    use_test_keys();
    let mut config = ConnectorsConfig::new(folder.join("data"));
    config.github_parts = Some(GitHubParts {
        app: Some(GitHubAppConfig { client_id: "Iv1.test".into(), slug: "codebot-test".into() }),
        api_url: "http://api.test/base".into(),
        http,
        now: Arc::new(|| codebot_connectors::serde_js::now_ms() as f64),
        upstream_url,
        proxy: true,
    });
    let connectors = Connectors::new(config);
    let effects = Arc::new(FakeEffects::default());
    connectors.set_effects(effects.clone());
    connectors.start().await;
    let mut registry = Registry::new();
    codebot_connectors::register(&mut registry, &connectors);
    (connectors, effects, Client::start(registry))
}

async fn wait_for_state(client: &mut Client, state: &str) -> Value {
    let started = Instant::now();
    loop {
        let reply = client.call("github-connector:status", Value::Null).await;
        if reply.ok()["state"] == state || started.elapsed() > Duration::from_secs(15) {
            return reply.ok().clone();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn post_mcp(url: &str, secret: Option<&str>, accept: &str, body: &Value) -> (u16, String, String) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut request = client.post(url).header("content-type", "application/json").header("accept", accept).body(body.to_string());
    if let Some(secret) = secret {
        request = request.header("authorization", format!("Bearer {secret}"));
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let kind = response.headers().get("content-type").and_then(|value| value.to_str().ok()).unwrap_or_default().to_owned();
    (status, kind, response.text().await.unwrap())
}

fn sse_data(text: &str) -> Vec<Value> {
    text.split("\n\n").filter_map(|block| block.strip_prefix("event: message\ndata: ")).map(|data| serde_json::from_str(data).unwrap()).collect()
}

const BOTH: &str = "application/json, text/event-stream";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn github_channels_answer_like_electron() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let folder = tempfile::tempdir().unwrap();
    let http = Arc::new(FakeHttp::default());
    let (upstream_url, upstream) = start_upstream().await;
    let (connectors, effects, mut client) = start(folder.path(), Arc::clone(&http), upstream_url).await;
    let github: &Arc<GitHubConnector> = connectors.github();
    let text = codebot_connectors::text::text;

    let disconnected = json!({ "available": true, "state": "disconnected", "login": null, "avatarUrl": null, "userCode": null, "verificationUri": null, "error": null });
    assert_eq!(client.call("github-connector:status", Value::Null).await.ok(), &disconnected);
    assert_eq!(client.call("github-connector:host-status", scoped(Value::Null)).await.ok(), &disconnected);
    assert_eq!(client.call("github-connector:repositories", Value::Null).await.ok(), &json!({ "repositories": [], "total": 0 }));
    assert!(github.mcp_server().is_none());

    script_sign_in(&http);
    let reply = client.call("github-connector:connect", Value::Null).await;
    let pending = json!({ "available": true, "state": "pending", "login": null, "avatarUrl": null, "userCode": "ABCD-1234", "verificationUri": "https://github.com/login/device", "error": null });
    assert_eq!(reply.ok(), &pending);
    assert_eq!(reply.event_names(), vec!["github-connector:changed", "github-connector:changed"]);
    assert_eq!(reply.events[0].1["userCode"], Value::Null);
    assert_eq!(reply.events[1].1, pending);
    let form = http.sent("POST", "https://github.com/login/device/code");
    assert_eq!(form[0].body.as_deref(), Some("client_id=Iv1.test"));

    let connected = wait_for_state(&mut client, "connected").await;
    assert_eq!(connected, json!({ "available": true, "state": "connected", "login": "octo", "avatarUrl": "https://avatars.test/octo", "userCode": null, "verificationUri": null, "error": null }));
    assert_eq!(effects.links.lock().unwrap().first().map(String::as_str), Some("https://github.com/login/device"));
    let polls = http.sent("POST", "https://github.com/login/oauth/access_token");
    assert_eq!(polls[0].body.as_deref(), Some("client_id=Iv1.test&device_code=device-1&grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code"));
    let user = &http.sent("GET", "https://api.github.com/user")[0];
    assert!(user.headers.contains(&("Authorization".to_owned(), "Bearer ghu_mock_access_token_0001".to_owned())));
    assert!(user.headers.contains(&("X-GitHub-Api-Version".to_owned(), "2022-11-28".to_owned())));

    let data = folder.path().join("data");
    let file = std::fs::read_to_string(data.join(codebot_connectors::GITHUB_CONNECTOR_FILE)).unwrap();
    assert!(file.starts_with("{\"version\":1,\"record\":\"") && file.ends_with("\"}\n"));
    assert!(!file.contains("ghu_mock"));
    let tools = data.join("provider-state").join("github");
    assert_eq!(std::fs::read_to_string(tools.join("token")).unwrap(), "ghu_mock_access_token_0001");
    assert_eq!(
        std::fs::read_to_string(tools.join("gh").join("hosts.yml")).unwrap(),
        "github.com:\n    users:\n        octo:\n            oauth_token: ghu_mock_access_token_0001\n    git_protocol: https\n    oauth_token: ghu_mock_access_token_0001\n    user: octo\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&tools).unwrap().permissions().mode() & 0o777, 0o700);
    }

    let environment = github.agent_environment(&Default::default(), codebot_connectors::github::tools::GitConfigForm::Count);
    assert_eq!(environment[0].0, "GH_CONFIG_DIR");
    assert_eq!(environment[1], ("GIT_CONFIG_COUNT".to_owned(), "3".to_owned()));
    assert_eq!(environment[2], ("GIT_CONFIG_KEY_0".to_owned(), "credential.https://github.com.helper".to_owned()));
    assert!(environment[5].1.starts_with("!f() { test \"$1\" = get || exit 0;"));
    // The agent variables hold no token (the helper reads the private files), and the tokens are redacted in logs.
    assert!(environment.iter().all(|(_, value)| !value.contains("ghu_mock") && !value.contains("ghr_mock")));
    let logged = codebot_connectors::redact::redact_text("token ghu_mock_access_token_0001 refresh ghr_mock_refresh_token_0001");
    assert!(!logged.contains("ghu_mock") && !logged.contains("ghr_mock"), "{logged}");

    http.answer("GET", "https://api.github.com/user/installations?per_page=100", vec![Ok((200, json!({ "installations": [{ "id": 7, "events": ALL_EVENTS }, { "id": 9 }] })))]);
    http.answer(
        "GET",
        "https://api.github.com/user/installations/7/repositories?per_page=100&page=1",
        vec![Ok((200, json!({ "total_count": 2, "repositories": [{ "full_name": "octo/zeta", "private": true }, { "full_name": "Octo/alpha", "private": false }] })))],
    );
    http.answer("GET", "https://api.github.com/user/installations/9/repositories?per_page=100&page=1", vec![Ok((200, json!({ "total_count": 0, "repositories": [] })))]);
    http.answer(
        "POST",
        "http://api.test/v1/github/public-repositories",
        vec![Ok((200, json!({ "repositories": [{ "installationId": 7, "fullName": "other/public" }, { "installationId": 5, "fullName": "x/y" }, { "installationId": 9, "fullName": "octo/ZETA" }] })))],
    );
    http.answer("POST", "http://api.test/v1/github/installation-tokens", vec![Ok((503, json!({})))]);
    let listed = json!({ "repositories": [
        { "fullName": "Octo/alpha", "private": false },
        { "fullName": "octo/zeta", "private": true },
        { "fullName": "other/public", "private": false },
    ], "total": 3 });
    assert_eq!(client.call("github-connector:repositories", Value::Null).await.ok(), &listed);
    assert_eq!(client.call("github-connector:host-repositories", scoped(Value::Null)).await.ok(), &listed);
    let catalog = github.workflow_catalog().await.unwrap();
    assert_eq!(catalog["repositories"][0], json!({ "fullName": "Octo/alpha", "private": false, "canWrite": false, "events": true }));

    let server = github.mcp_server().unwrap();
    let url = server["url"].as_str().unwrap().to_owned();
    assert!(url.starts_with("http://127.0.0.1:") && url.ends_with("/mcp"));
    let secret = github.mcp_authorization().await.unwrap();
    assert!(secret.len() >= 32);

    assert_eq!(post_mcp(&url, None, BOTH, &json!({})).await, (401, "application/json".to_owned(), "{\"error\":\"unauthorized\"}".to_owned()));
    assert_eq!(post_mcp(&url, Some("wrong"), BOTH, &json!({})).await.0, 401);
    let initialize = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "agent", "version": "1" } } });
    let (status, kind, body) = post_mcp(&url, Some(&secret), BOTH, &initialize).await;
    assert_eq!((status, kind.as_str()), (200, "text/event-stream"));
    assert_eq!(
        body,
        "event: message\ndata: {\"result\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{\"tools\":{}},\"serverInfo\":{\"name\":\"github\",\"version\":\"1.0.0\"},\"instructions\":\"Use GitHub tools.\"},\"jsonrpc\":\"2.0\",\"id\":1}\n\n"
    );
    let (status, _, body) = post_mcp(&url, Some(&secret), "application/json", &initialize).await;
    assert_eq!(status, 406);
    assert_eq!(body, "{\"jsonrpc\":\"2.0\",\"error\":{\"code\":-32000,\"message\":\"Not Acceptable: Client must accept both application/json and text/event-stream\"},\"id\":null}");
    assert_eq!(post_mcp(&url, Some(&secret), BOTH, &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await.0, 202);
    assert_eq!(post_mcp(&url, Some(&secret), BOTH, &json!({ "nope": 1 })).await.0, 500);

    let (_, _, body) = post_mcp(&url, Some(&secret), BOTH, &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).await;
    let tools_list = sse_data(&body);
    assert_eq!(tools_list[0]["result"]["tools"].as_array().unwrap().len(), 1);
    assert_eq!(tools_list[0]["result"]["tools"][0]["name"], "get_file");

    http.answer("GET", "https://api.github.com/repos/octo/missing", vec![Ok((404, json!({ "message": "Not Found" })))]);
    let call = json!({ "jsonrpc": "2.0", "id": "c1", "method": "tools/call", "params": { "name": "get_file", "arguments": { "owner": "octo", "repo": "missing", "path": "README.md" } } });
    let (_, _, body) = post_mcp(&url, Some(&secret), BOTH, &call).await;
    let answered = sse_data(&body);
    let content = answered[0]["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert!(content[1]["text"].as_str().unwrap().starts_with("CodeBot cannot see octo/missing on GitHub."));
    assert_eq!(answered[0]["id"], "c1");

    let big = json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "big", "arguments": {} } });
    let (_, _, body) = post_mcp(&url, Some(&secret), BOTH, &big).await;
    let cut = sse_data(&body)[0]["result"]["content"][0]["text"].as_str().unwrap().to_owned();
    assert!(cut.starts_with(&"a".repeat(40_000)));
    assert!(cut.ends_with("\n[CodeBot cut this result: you got the first 40000 of 50000 characters. To read more, call the tool again with its pagination or filter arguments, such as a smaller page size or the next page. For a large file, clone the repository and read the file there.]"));

    let broken = json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "broken" } });
    let (_, _, body) = post_mcp(&url, Some(&secret), BOTH, &broken).await;
    assert_eq!(sse_data(&body)[0], json!({ "jsonrpc": "2.0", "id": 4, "error": { "code": -32602, "message": "MCP error -32602: bad arguments" } }));
    let (_, _, body) = post_mcp(&url, Some(&secret), BOTH, &json!({ "jsonrpc": "2.0", "id": 5, "method": "completion/complete", "params": {} })).await;
    assert_eq!(sse_data(&body)[0]["error"], json!({ "code": -32601, "message": "Method not found" }));

    let seen = upstream.seen.lock().unwrap().clone();
    assert_eq!(seen[0].2["method"], "initialize");
    assert_eq!(seen[0].0.as_deref(), Some("Bearer ghu_mock_access_token_0001"));
    assert_eq!(seen[1].2["method"], "notifications/initialized");
    assert_eq!(seen[1].1.as_deref(), Some("session-1"));

    effects.links.lock().unwrap().clear();
    let reply = client.call("github-connector:disconnect", Value::Null).await;
    assert_eq!(reply.ok(), &disconnected);
    assert_eq!(reply.event_names(), vec!["github-connector:changed"]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(*effects.links.lock().unwrap(), vec!["https://github.com/settings/connections/applications/Iv1.test".to_owned()]);
    assert!(!data.join(codebot_connectors::GITHUB_CONNECTOR_FILE).exists());
    assert!(!tools.exists());
    assert_eq!(post_mcp(&url, Some(&secret), BOTH, &initialize).await.0, 503);

    http.answer("POST", "https://github.com/login/device/code", vec![Ok((200, json!({ "error": "device_flow_disabled" })))]);
    let reply = client.call("github-connector:connect", Value::Null).await;
    assert_eq!(reply.ok()["error"], json!(text("error.connector.githubDeviceFlowDisabled")));
    assert_eq!(reply.ok()["state"], "disconnected");
    http.answer("POST", "https://github.com/login/device/code", vec![Err(HttpError::Offline)]);
    assert_eq!(client.call("github-connector:connect", Value::Null).await.ok()["error"], json!(text("error.connector.githubOffline")));
    http.answer("POST", "https://github.com/login/device/code", vec![Ok((502, Value::String("<html>".into())))]);
    assert_eq!(client.call("github-connector:connect", Value::Null).await.ok()["error"], json!("GitHub sent an unexpected answer: HTTP 502"));
    http.answer("POST", "https://github.com/login/device/code", vec![Ok((200, json!({ "error": "weird", "error_description": "it broke" })))]);
    assert_eq!(client.call("github-connector:connect", Value::Null).await.ok()["error"], json!("GitHub sent an unexpected answer: weird: it broke"));
    let reply = client.call("github-connector:cancel", Value::Null).await;
    assert_eq!(reply.ok(), &disconnected);

    effects.capabilities.lock().unwrap().push("s1:connectors-v1".into());
    effects.remote_answers.lock().unwrap().insert(
        "s1/v1/admin/connectors/github/status".into(),
        json!({ "available": true, "state": "connected", "login": "host", "avatarUrl": null, "userCode": null, "verificationUri": null, "error": null, "installUrl": "https://github.com/apps/x/installations/new", "revokeUrl": "https://evil.test/revoke", "extra": 1 }),
    );
    let remote = |payload: Value| json!({ "serverId": "s1", "payload": payload });
    let reply = client.call("github-connector:host-status", remote(Value::Null)).await;
    assert_eq!(reply.ok(), &json!({ "available": true, "state": "connected", "login": "host", "avatarUrl": null, "userCode": null, "verificationUri": null, "error": null }));
    effects.links.lock().unwrap().clear();
    client.call("github-connector:host-open-install", remote(Value::Null)).await.ok();
    assert_eq!(*effects.links.lock().unwrap(), vec!["https://github.com/apps/x/installations/new".to_owned()]);
    let reply = client.call("github-connector:host-status", json!({ "serverId": "s2" })).await;
    assert_eq!(reply.message(), text("error.team.connectorsUnsupported"));
    effects.remote_answers.lock().unwrap().insert("s1/v1/admin/connectors/github/repositories".into(), json!({ "repositories": [{ "fullName": 3 }], "total": 1 }));
    let reply = client.call("github-connector:host-repositories", remote(Value::Null)).await;
    assert_eq!(reply.message(), "The host returned data that this app could not safely use.");
    assert_eq!(reply.reference(), Some("code/protocol_error"));
    assert_eq!(client.call("github-connector:host-status", json!({ "serverId": " " })).await.message(), "serverId is required.");

    connectors.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_on_another_computer_opens_the_pages_there() {
    let folder = tempfile::tempdir().unwrap();
    let http = Arc::new(FakeHttp::default());
    script_sign_in(&http);
    let (_connectors, effects, mut client) = start(folder.path(), Arc::clone(&http), "http://127.0.0.1:9/mcp/".into()).await;
    let [status, connect, cancel, disconnect] = codebot_connectors::github::ipc::FOR_ANOTHER_COMPUTER;
    let pages = |status: &Value| {
        assert_eq!(status["installUrl"], "https://github.com/apps/codebot-test/installations/new");
        assert_eq!(status["revokeUrl"], "https://github.com/settings/connections/applications/Iv1.test");
        status["state"].clone()
    };
    for (method, state) in [(status, "disconnected"), (connect, "pending"), (cancel, "disconnected"), (connect, "pending")] {
        assert_eq!(pages(client.call(method, scoped(json!({}))).await.ok()), state, "{method}");
    }
    assert_eq!(client.call(status, scoped(json!({}))).await.ok()["userCode"], "ABCD-1234");
    wait_for_state(&mut client, "connected").await;
    assert_eq!(pages(client.call(disconnect, scoped(json!({}))).await.ok()), "disconnected");
    assert!(effects.links.lock().unwrap().is_empty(), "no page opens on this computer");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn github_without_an_app_is_unavailable() {
    let folder = tempfile::tempdir().unwrap();
    use_test_keys();
    let mut config = ConnectorsConfig::new(folder.path().join("data"));
    config.github_parts = Some(GitHubParts {
        app: None,
        api_url: "http://api.test".into(),
        http: Arc::new(FakeHttp::default()),
        now: Arc::new(|| 0.0),
        upstream_url: "http://127.0.0.1:9/".into(),
        proxy: true,
    });
    let connectors = Connectors::new(config);
    let mut registry = Registry::new();
    codebot_connectors::register(&mut registry, &connectors);
    let mut client = Client::start(registry);
    let reply = client.call("github-connector:status", Value::Null).await;
    assert_eq!(reply.ok(), &json!({ "available": false, "state": "disconnected", "login": null, "avatarUrl": null, "userCode": null, "verificationUri": null, "error": null }));
    assert_eq!(client.call("github-connector:connect", Value::Null).await.message(), "This build of CodeBot has no GitHub App.");
    assert_eq!(client.call("github-connector:open-install", Value::Null).await.ok(), &Value::Null);
    assert!(connectors.github().mcp_server().is_none());
}
