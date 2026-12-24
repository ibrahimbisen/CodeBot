//! GitHub and webhook triggers and the GitHub output, from the event to the change, against a fake GitHub on this
//! computer.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use codebot_app_services::AppServices;
use codebot_connectors::github::http::SystemHttp;
use codebot_connectors::github::rest::GitHubRest;
use codebot_db::endpoints::MainDb;
use codebot_workflow_app::db::Database;
use codebot_workflow_app::workflows::github_side::rest_failure;
use codebot_workflow_app::workflows::{GitHubFailure, WorkflowGitHub, Workflows, WorkflowsConfig};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

/// The lists that "run on the last event" reads: one issue (5) and one pull request (7).
fn listed(path: &str, base: &str) -> Option<Value> {
    let ada = json!({ "login": "ada" });
    let at = "2026-12-24T00:00:00Z";
    let issue = json!({ "number": 5, "title": "Broken", "body": "@codebot look", "user": ada, "created_at": at,
        "labels": [{ "name": "bug" }], "assignees": [ada] });
    let pull = json!({ "number": 7, "title": "Fix", "body": "", "user": ada, "created_at": at, "merged_at": at,
        "head": { "sha": "abc", "ref": "fix" }, "base": { "ref": "main" }, "requested_reviewers": [ada] });
    let route = path.strip_prefix("/repos/o/r/")?.split('?').next()?;
    Some(match route {
        "issues" => json!([issue]),
        "issues/5" => issue,
        "issues/comments" => json!([{ "id": 9, "body": "@codebot hi", "user": ada, "created_at": at,
            "issue_url": format!("{base}/repos/o/r/issues/5") }]),
        "pulls" => json!([pull]),
        "pulls/7/reviews" => json!([{ "id": 3, "state": "approved", "body": "", "user": ada }]),
        "commits/abc/check-suites" => json!({ "check_suites": [{ "conclusion": "failure", "app": { "name": "CI" } }] }),
        _ => return None,
    })
}

/// `(method, path, token)` of each request, answered as GitHub does.
async fn fake_github() -> (String, Seen) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let seen: Seen = Arc::default();
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let mut data = Vec::new();
            let mut buffer = [0u8; 4096];
            let head = loop {
                let read = socket.read(&mut buffer).await.unwrap_or(0);
                data.extend_from_slice(&buffer[..read]);
                let text = String::from_utf8_lossy(&data).to_string();
                let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                let length = head
                    .lines()
                    .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").map(|n| n.trim().parse().unwrap_or(0)))
                    .unwrap_or(0usize);
                if body.len() >= length || read == 0 {
                    break head.to_owned();
                }
            };
            let mut first = head.lines().next().unwrap_or_default().split(' ');
            let (method, path) = (first.next().unwrap_or_default().to_owned(), first.next().unwrap_or_default().to_owned());
            let token = head
                .lines()
                .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
                .and_then(|line| line.rsplit(' ').next())
                .unwrap_or_default()
                .to_owned();
            log.lock().unwrap().push((method.clone(), path.clone(), token));
            let (status, body) = if let Some(body) = (method == "GET").then(|| listed(&path, &format!("http://{address}"))).flatten() {
                (200, body)
            } else if path.starts_with("/repos/o/r/labels") {
                (200, json!([{ "name": "bug", "color": "f00" }]))
            } else if path.starts_with("/repos/o/r/assignees") {
                (200, json!([{ "login": "ada" }]))
            } else if path.starts_with("/repos/o/locked/") {
                (403, json!({ "message": "Issue is locked" }))
            } else {
                (200, json!({ "id": 1, "number": 5 }))
            };
            let body = body.to_string();
            let answer = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    (base, seen)
}

fn rest(base: &str) -> GitHubRest {
    GitHubRest::new(
        base,
        Arc::new(SystemHttp),
        Arc::new(|repository: String| Box::pin(async move { Some(("user".to_owned(), (repository != "o/readonly").then(|| "app".to_owned()))) })),
        Arc::new(|_, _| Box::pin(async { None })),
    )
}

struct Side(GitHubRest, Arc<Mutex<Vec<String>>>);

#[async_trait]
impl WorkflowGitHub for Side {
    fn watch(&self, repositories: Vec<String>) {
        *self.1.lock().unwrap() = repositories;
    }
    fn api(&self) -> bool {
        true
    }
    fn app_slug(&self) -> Option<String> {
        Some("codebot".to_owned())
    }
    async fn recent_events(&self, repository: &str, event: &str) -> Result<Vec<Value>, GitHubFailure> {
        self.0.recent_events(repository, event).await.map_err(rest_failure)
    }
    async fn change(&self, change: Value) -> Result<Value, GitHubFailure> {
        self.0.change(&change).await.map_err(rest_failure)
    }
}

#[tokio::test]
async fn the_rest_client_reads_and_writes_with_the_right_token() {
    let (base, seen) = fake_github().await;
    let rest = rest(&base);
    assert_eq!(rest.options("o/r").await.unwrap(), json!({ "labels": [{ "name": "bug", "color": "f00" }], "people": ["ada"] }));
    let change = |repository: &str| json!({ "action": "comment", "repository": repository, "number": 5, "body": "Hi" });
    assert_eq!(rest.change(&change("o/r")).await.unwrap()["created"], json!({ "kind": "comment", "id": 1 }));
    // Without the app's token of the repository nothing is written as the person.
    assert_eq!(rest.change(&change("o/readonly")).await.unwrap_err().code, "noWrite");
    assert_eq!(rest.change(&change("o/locked")).await.unwrap_err().code, "locked");
    assert_eq!(rest.change(&change("o/r/../../user")).await.unwrap_err().code, "noAccess");
    let seen = seen.lock().unwrap();
    assert!(seen.iter().all(|(method, _, token)| method == "GET" || token == "app"), "{seen:?}");
    assert!(seen.iter().all(|(_, path, _)| !path.contains("readonly") && !path.contains("..")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn github_and_webhook_events_start_their_workflows() {
    let (base, seen) = fake_github().await;
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("user-data");
    std::fs::create_dir_all(&data).unwrap();
    let db = Arc::new(MainDb::new(Some(data.clone())));
    db.call("db:init", &json!({ "userData": data, "appVersion": "0.80.0" })).unwrap();
    let workflows = Workflows::new(WorkflowsConfig {
        db: Database::new(Arc::clone(&db), data, None),
        services: AppServices::not_ready(),
        emit: Arc::new(|_, _| {}),
    });
    let watched: Arc<Mutex<Vec<String>>> = Arc::default();
    workflows.set_github(Arc::new(Side(rest(&base), Arc::clone(&watched))));
    let node = |id: &str, kind: &str, fields: Value| json!({ "id": id, "kind": kind, "at": { "x": 0, "y": 0 }, "fields": fields });
    let graph = json!({
        "nodes": [
            node("t", "trigger", json!({ "trigger": "github", "repository": "o/r", "event": "issue.opened" })),
            node("o", "output", json!({ "target": "github", "action": "close", "repository": "o/r", "item": "event" })),
            node("h", "trigger", json!({ "trigger": "webhook" })),
        ],
        "edges": [{ "id": "e", "from": "t", "to": "o", "type": "text" }],
        "strokes": [],
    });
    let made = workflows.create(json!({ "title": "W", "graph": graph })).await.unwrap();
    let id = made["summary"]["id"].as_str().unwrap().to_owned();
    assert_eq!(*watched.lock().unwrap(), ["o/r"]);

    let body = json!({ "action": "opened", "repository": { "full_name": "o/r" }, "sender": { "login": "ada" },
        "issue": { "number": 5, "title": "Broken", "body": "", "user": { "login": "ada" } } });
    assert_eq!(workflows.receive_github("issues", "d1", &body).await.unwrap(), "saved");
    assert_eq!(workflows.receive_github("push", "d2", &body).await.unwrap(), "unwatched");
    for _ in 0..200 {
        if seen.lock().unwrap().iter().any(|(method, _, _)| method == "PATCH") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(seen.lock().unwrap().iter().filter(|(method, path, _)| method == "PATCH" && path == "/repos/o/r/issues/5").count(), 1);
    // The same delivery again changes nothing.
    workflows.receive_github("issues", "d1", &body).await.unwrap();
    let history = workflows.github_history(id.clone()).await.unwrap();
    assert_eq!(history["deliveries"].as_array().unwrap().len(), 1, "{history}");
    assert_eq!(history["deliveries"][0]["outcome"], "started");

    workflows.github_offline(1_700_000_000_000, 1_700_000_060_000).await.unwrap();
    let history = workflows.github_history(id.clone()).await.unwrap();
    assert!(history["deliveries"].as_array().unwrap().iter().any(|delivery| delivery["reason"] == "offline"), "{history}");

    let event = json!({ "deliveryId": "w1", "eventType": "build.done", "data": { "ok": true },
        "occurredAt": "2026-12-24T00:00:00.000Z", "receivedAt": "2026-12-24T00:00:00.000Z" });
    let delivery = json!({ "workflowId": id, "nodeId": "h", "event": event });
    let first = workflows.receive_webhook(&delivery).await.unwrap();
    assert_eq!(first["kind"], "started", "{first}");
    assert_eq!(workflows.receive_webhook(&delivery).await.unwrap()["kind"], "duplicate");
    let gone = json!({ "workflowId": id, "nodeId": "t", "event": event });
    assert_eq!(workflows.receive_webhook(&gone).await.unwrap()["kind"], "gone");

    workflows.set_paused(json!({ "workflowId": id, "paused": true })).await.unwrap();
    assert!(watched.lock().unwrap().is_empty());
}

struct App {
    workflows: Arc<Workflows>,
    seen: Seen,
    base: String,
    _temp: tempfile::TempDir,
}

async fn app() -> App {
    let (base, seen) = fake_github().await;
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("user-data");
    std::fs::create_dir_all(&data).unwrap();
    let db = Arc::new(MainDb::new(Some(data.clone())));
    db.call("db:init", &json!({ "userData": data, "appVersion": "0.80.0" })).unwrap();
    let workflows = Workflows::new(WorkflowsConfig {
        db: Database::new(Arc::clone(&db), data, None),
        services: AppServices::not_ready(),
        emit: Arc::new(|_, _| {}),
    });
    workflows.set_github(Arc::new(Side(rest(&base), Arc::default())));
    App { workflows, seen, base, _temp: temp }
}

fn node(id: &str, kind: &str, fields: Value) -> Value {
    json!({ "id": id, "kind": kind, "at": { "x": 0, "y": 0 }, "fields": fields })
}

const EVENTS: [&str; 12] = [
    "issue.opened", "issue.closed", "issue.labeled", "pr.opened", "pr.updated", "pr.reviewRequested",
    "pr.reviewSubmitted", "pr.checksFailed", "pr.merged", "comment", "mention", "assigned",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_github_trigger_starts_from_its_event() {
    let app = app().await;
    let nodes: Vec<Value> = EVENTS
        .iter()
        .map(|event| node(event, "trigger", json!({ "trigger": "github", "repository": "o/r", "event": event })))
        .collect();
    let graph = json!({ "nodes": nodes, "edges": [], "strokes": [] });
    let made = app.workflows.create(json!({ "title": "W", "graph": graph })).await.unwrap();
    let id = made["summary"]["id"].as_str().unwrap().to_owned();
    let rest = rest(&app.base);
    for (index, event) in EVENTS.iter().enumerate() {
        // The newest event of GitHub's lists, as "run on the last event" reads it, comes as a delivery.
        let found = rest.recent_events("o/r", event).await.unwrap();
        let first = found.first().unwrap_or_else(|| panic!("no recent {event}"));
        let name = first["event"].as_str().unwrap();
        let answer = app.workflows.receive_github(name, &format!("d{index}"), &first["body"]).await.unwrap();
        assert_eq!(answer, "saved", "{event}: {first}");
        // The button "run on the last event" of the trigger.
        let input = json!({ "workflowId": id, "nodeId": event, "requestId": format!("r{index}") });
        app.workflows.github_last_event(input).await.unwrap_or_else(|failure| panic!("{event}: {}", failure.message));
    }
    let mut history = Value::Null;
    for _ in 0..400 {
        history = app.workflows.github_history(id.clone()).await.unwrap();
        let deliveries = history["deliveries"].as_array().unwrap();
        if EVENTS.iter().all(|event| deliveries.iter().any(|delivery| delivery["nodeId"] == *event && delivery["outcome"] == "started")) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("not every trigger started: {history}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_github_output_changes_github() {
    let app = app().await;
    let mut nodes = vec![
        node("t", "trigger", json!({ "trigger": "github", "repository": "o/r", "event": "pr.opened" })),
        node("x", "prompt", json!({ "text": "Hello" })),
    ];
    let mut edges = Vec::new();
    let actions = [
        "comment", "label.add", "label.remove", "assign", "review.request", "review.approve", "review.changes", "close",
        "reopen", "issue.create",
    ];
    for action in actions {
        nodes.push(node(action, "output", json!({ "target": "github", "action": action, "repository": "o/r",
            "item": "event", "labels": "bug", "person": "ada", "title": "New" })));
        for from in ["t", "x"] {
            edges.push(json!({ "id": format!("{from}-{action}"), "from": from, "to": action, "type": "text" }));
        }
    }
    let graph = json!({ "nodes": nodes, "edges": edges, "strokes": [] });
    app.workflows.create(json!({ "title": "W", "graph": graph })).await.unwrap();
    let found = rest(&app.base).recent_events("o/r", "pr.opened").await.unwrap();
    app.workflows.receive_github("pull_request", "d1", &found[0]["body"]).await.unwrap();
    let expected = [
        ("POST", "/repos/o/r/issues/7/comments", 1),
        ("POST", "/repos/o/r/issues/7/labels", 1),
        ("DELETE", "/repos/o/r/issues/7/labels/bug", 1),
        ("POST", "/repos/o/r/issues/7/assignees", 1),
        ("POST", "/repos/o/r/pulls/7/requested_reviewers", 1),
        ("POST", "/repos/o/r/pulls/7/reviews", 2),
        ("PATCH", "/repos/o/r/issues/7", 2),
        ("POST", "/repos/o/r/issues", 1),
    ];
    let count = |method: &str, path: &str| app.seen.lock().unwrap().iter().filter(|seen| seen.0 == method && seen.1 == path).count();
    for _ in 0..400 {
        if expected.iter().all(|(method, path, times)| count(method, path) >= *times) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    for (method, path, times) in expected {
        assert_eq!(count(method, path), times, "{method} {path}: {:?}", app.seen.lock().unwrap());
    }
}
