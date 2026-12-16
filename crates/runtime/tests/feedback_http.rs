//! `FeedbackSender` against a local mock of the account service: the requests it sends (path, JSON body, headers)
//! and how it reads each answer (success, 204, rate limits, the withdraw error codes, bodies that do not decode).
//! The transport here is a plain HTTP/1.1 client over `std::net`; the real one is the account service session.

use codebot_runtime::tools::ToolError;
use codebot_runtime::tools::net::BoxFuture;
use codebot_runtime::tools::net::feedback::{self, AgentFeedback, SendResult, WithdrawResult};
use codebot_runtime::tools::net::feedback_http::{
    AuthFailure, AuthResponse, AuthTransport, FeedbackSender,
};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

/// One request the mock server received.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    content_type: Option<String>,
    authorization: Option<String>,
    body: Value,
}

/// One canned answer: status, extra headers, body.
type Canned = (u16, Vec<(&'static str, &'static str)>, &'static str);

struct MockServer {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl MockServer {
    fn start(answers: Vec<Canned>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        thread::spawn(move || {
            for answer in answers {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let request = read_request(&stream);
                log.lock().unwrap().push(request);
                write_answer(stream, answer);
            }
        });
        Self { port, seen }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

fn read_request(stream: &TcpStream) -> Seen {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut parts = line.split_whitespace();
    let (method, path) = (
        parts.next().unwrap().to_string(),
        parts.next().unwrap().to_string(),
    );
    let (mut length, mut content_type, mut authorization) = (0usize, None, None);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').unwrap();
        let value = value.trim().to_string();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.parse().unwrap(),
            "content-type" => content_type = Some(value),
            "authorization" => authorization = Some(value),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    Seen {
        method,
        path,
        content_type,
        authorization,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    }
}

fn write_answer(mut stream: TcpStream, (status, headers, body): Canned) {
    let mut head = format!(
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body.as_bytes()).unwrap();
}

/// A minimal account service session: a bearer token and HTTP/1.1 over a plain socket.
struct PlainTransport {
    port: u16,
    signed_in: AtomicBool,
}

impl PlainTransport {
    fn post_blocking(&self, path: &str, body: &str) -> Result<AuthResponse, AuthFailure> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port))
            .map_err(|e| AuthFailure::Other(e.to_string()))?;
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nAuthorization: Bearer token-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream
            .write_all(request.as_bytes())
            .map_err(|e| AuthFailure::Other(e.to_string()))?;
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .map_err(|e| AuthFailure::Other(e.to_string()))?;
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("head");
        let head = String::from_utf8_lossy(&raw[..split]).to_string();
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let retry_after = lines
            .filter_map(|l| l.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
            .map(|(_, v)| v.trim().to_string());
        Ok(AuthResponse {
            status,
            retry_after,
            body: raw[split + 4..].to_vec(),
        })
    }
}

impl AuthTransport for PlainTransport {
    fn signed_in(&self) -> bool {
        self.signed_in.load(Ordering::SeqCst)
    }
    fn post_json<'a>(
        &'a self,
        path: &'a str,
        body: String,
    ) -> BoxFuture<'a, Result<AuthResponse, AuthFailure>> {
        Box::pin(async move { self.post_blocking(path, &body) })
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
}

fn sender(server: &MockServer) -> (FeedbackSender, Arc<PlainTransport>) {
    let transport = Arc::new(PlainTransport {
        port: server.port,
        signed_in: AtomicBool::new(true),
    });
    (FeedbackSender::new(transport.clone()), transport)
}

fn report() -> feedback::Feedback {
    let input = json!({
        "kind": "idea", "title": "Dark mode", "version": "1.2.3", "os": "macOS 15.1 (arm64)", "providerVersion": null,
        "model": null, "effort": null, "recentErrors": "", "host": "Desktop app", "surface": "Desktop app", "foundBy": "user",
        "sameAs": null, "platform": "macOS", "installSource": "Other", "provider": "Not related to a provider",
        "type": "New feature", "problem": "Too bright", "proposal": "Add it",
    });
    feedback::parse_feedback(&input).expect("a valid report")
}

fn failed(result: Result<impl std::fmt::Debug, ToolError>) -> String {
    match result {
        Err(ToolError::Failed(message)) => message,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[tokio::test]
async fn send_posts_the_report_and_reads_the_issue() {
    let server = MockServer::start(vec![
        (
            200,
            vec![],
            r#"{"url":"https://github.com/ibrahimbisen/CodeBot/issues/12","number":12,"comment":true}"#,
        ),
        (
            429,
            vec![("Retry-After", "120")],
            r#"{"error":{"code":"feedback_daily_limit","message":"Daily limit."}}"#,
        ),
        (
            429,
            vec![],
            r#"{"error":{"code":"rate_limited","message":"Slow down."}}"#,
        ),
        (500, vec![], "oops"),
        (200, vec![], r#"{"url":"https://x","number":"12"}"#),
        (200, vec![], "not json"),
    ]);
    let (sender, _) = sender(&server);
    let report = report();

    let sent = sender.send(&report).await.unwrap();
    assert_eq!(
        sent,
        SendResult::Sent {
            url: "https://github.com/ibrahimbisen/CodeBot/issues/12".into(),
            number: 12.0,
            comment: true
        }
    );
    let seen = &server.seen()[0];
    assert_eq!(
        (seen.method.as_str(), seen.path.as_str()),
        ("POST", "/v1/feedback")
    );
    assert_eq!(seen.content_type.as_deref(), Some("application/json"));
    assert_eq!(seen.authorization.as_deref(), Some("Bearer token-1"));
    assert_eq!(seen.body, report.to_json());

    assert_eq!(
        sender.send(&report).await.unwrap(),
        SendResult::Limited {
            daily: true,
            retry_after_seconds: Some(120.0)
        }
    );
    assert_eq!(
        sender.send(&report).await.unwrap(),
        SendResult::Limited {
            daily: false,
            retry_after_seconds: None
        }
    );
    assert_eq!(
        failed(sender.send(&report).await),
        "The account service returned an error."
    );
    assert_eq!(failed(sender.send(&report).await), "Invalid number.");
    assert_eq!(
        failed(sender.send(&report).await),
        "The account service did not answer with JSON."
    );
    assert_eq!(server.seen().len(), 6);
}

#[tokio::test]
async fn similar_issues_are_read_and_failures_mean_none() {
    let server = MockServer::start(vec![
        (
            200,
            vec![],
            r#"{"issues":[{"number":4,"title":"Crash","url":"https://x/4"},7,{"number":5,"title":"Hang","url":"https://x/5","summary":"Stops."}]}"#,
        ),
        (200, vec![], r#"{"issues":"none"}"#),
        (
            200,
            vec![],
            r#"{"issues":[{"number":4,"title":3,"url":"u"}]}"#,
        ),
        (
            503,
            vec![],
            r#"{"error":{"code":"down","message":"Down."}}"#,
        ),
    ]);
    let (sender, transport) = sender(&server);
    let issues = sender.similar("Crash on start").await;
    assert_eq!(server.seen()[0].path, "/v1/feedback/similar");
    assert_eq!(server.seen()[0].body, json!({ "title": "Crash on start" }));
    assert_eq!(
        issues
            .iter()
            .map(|i| (
                i.number,
                i.title.as_str(),
                i.url.as_str(),
                i.summary.as_str()
            ))
            .collect::<Vec<_>>(),
        vec![
            (4.0, "Crash", "https://x/4", ""),
            (5.0, "Hang", "https://x/5", "Stops.")
        ]
    );
    assert!(sender.similar("a").await.is_empty());
    assert!(sender.similar("a").await.is_empty());
    assert!(sender.similar("a").await.is_empty());

    // Signed out: nothing is sent.
    transport.signed_in.store(false, Ordering::SeqCst);
    assert!(sender.similar("a").await.is_empty());
    assert_eq!(sender.send(&report()).await.unwrap(), SendResult::SignedOut);
    assert_eq!(sender.withdraw(3).await.unwrap(), WithdrawResult::SignedOut);
    assert!(!sender.signed_in());
    assert_eq!(server.seen().len(), 4);
}

#[tokio::test]
async fn withdraw_reads_the_service_codes() {
    let error = |code: &'static str| -> Canned {
        let body: &'static str = Box::leak(
            format!(r#"{{"error":{{"code":"{code}","message":"No: {code}."}}}}"#).into_boxed_str(),
        );
        (409, vec![], body)
    };
    let server = MockServer::start(vec![
        (200, vec![], r#"{"withdrawn":true}"#),
        (204, vec![], ""),
        error("feedback_not_yours"),
        error("feedback_withdraw_unavailable"),
        error("github_app_unavailable"),
        error("feedback_unavailable"),
        error("feedback_moved"),
        (
            429,
            vec![("Retry-After", "30")],
            r#"{"error":{"code":"rate_limited","message":"Later."}}"#,
        ),
        error("something_else"),
    ]);
    let (sender, _) = sender(&server);
    assert_eq!(
        sender.withdraw(12).await.unwrap(),
        WithdrawResult::Withdrawn
    );
    assert_eq!(server.seen()[0].path, "/v1/feedback/withdraw");
    assert_eq!(server.seen()[0].body, json!({ "number": 12 }));
    // 204 has no body: `decodeRecord(undefined)` fails.
    assert_eq!(
        failed(sender.withdraw(12).await),
        "Invalid Withdrawn feedback."
    );
    assert_eq!(sender.withdraw(12).await.unwrap(), WithdrawResult::NotYours);
    assert_eq!(
        sender.withdraw(12).await.unwrap(),
        WithdrawResult::Unavailable
    );
    assert_eq!(
        sender.withdraw(12).await.unwrap(),
        WithdrawResult::Unavailable
    );
    assert_eq!(
        sender.withdraw(12).await.unwrap(),
        WithdrawResult::Unavailable
    );
    assert_eq!(sender.withdraw(12).await.unwrap(), WithdrawResult::Moved);
    assert_eq!(
        sender.withdraw(12).await.unwrap(),
        WithdrawResult::Limited {
            retry_after_seconds: Some(30.0)
        }
    );
    assert_eq!(failed(sender.withdraw(12).await), "No: something_else.");
}

#[tokio::test]
async fn a_closed_port_is_a_plain_failure() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let transport = Arc::new(PlainTransport {
        port,
        signed_in: AtomicBool::new(true),
    });
    let sender = FeedbackSender::new(transport);
    assert!(!failed(sender.send(&report()).await).is_empty());
    assert!(sender.similar("a").await.is_empty());
}
