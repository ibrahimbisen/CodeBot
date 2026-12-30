//! The Slack adapter, events transport and Socket Mode client against local mock servers.
mod common;

use codebot_messaging::backoff::ClientEnd;
use codebot_messaging::ingress::{Ingress, LocalIngress};
use codebot_messaging::slack::adapter::SlackAdapter;
use codebot_messaging::slack::socket_mode::{SlackSocketMode, SocketModeOptions};
use codebot_messaging::slack::transport::SlackEventsTransport;
use codebot_messaging::slack::web_api::SlackWebApi;
use codebot_messaging::types::*;
use codebot_messaging::ws::Message;
use common::{Mock, RecordingSink, Reply, Request, wait_for};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

fn form(request: &Request) -> HashMap<String, String> {
    url::form_urlencoded::parse(&request.body)
        .into_owned()
        .collect()
}

fn ok(extra: Value) -> Reply {
    let mut body = json!({"ok": true});
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    Reply::json(200, body)
}

fn failed(code: &str) -> Reply {
    Reply::json(200, json!({"ok": false, "error": code}))
}

fn target() -> MessageTarget {
    MessageTarget {
        platform_channel_id: "C1".into(),
        reply_thread_id: Some("100.1".into()),
    }
}

fn adapter(mock: &Mock) -> SlackAdapter {
    let noop: common_delay::Delay = Arc::new(|_| Box::pin(async {}));
    SlackAdapter::new(
        SlackWebApi::new("xoxb-test", Some(&mock.origin), Arc::new(|_| {})).with_delay(noop),
    )
}

mod common_delay {
    pub use codebot_messaging::slack::web_api::Delay;
}

fn slack_server(request: &Request) -> Reply {
    let method = request.path.strip_prefix("/api/").unwrap_or("");
    let params = form(request);
    match method {
        "auth.test" => {
            ok(json!({"team_id": "T1", "team": "Acme", "user_id": "UBOT", "bot_id": "B1"}))
                .header("x-oauth-scopes", "chat:write, channels:read")
        }
        "bots.info" => ok(json!({"bot": {"app_id": "A1"}})),
        "chat.postMessage" => ok(json!({"ts": "200.5"})),
        "chat.update"
        | "chat.delete"
        | "chat.postEphemeral"
        | "files.completeUploadExternal"
        | "conversations.join" => ok(json!({})),
        "reactions.add" => failed("already_reacted"),
        "reactions.remove" => failed("no_reaction"),
        "users.info" => match params.get("user").map(String::as_str) {
            Some("U1") => ok(
                json!({"user": {"name": "ann", "profile": {"display_name": "", "real_name": " Ann  Lee "}}}),
            ),
            _ => failed("user_not_found"),
        },
        "conversations.info" => ok(json!({"channel": {"name": "general"}})),
        "conversations.replies" => ok(json!({"messages": [
            {"ts": "100.1", "user": "U1", "text": "question <@UBOT> and <@U1>", "reply_count": 2},
            {"ts": "100.2", "user": "UBOT", "text": "my answer"},
            {"ts": "100.3", "bot_id": "B9", "text": "bot chatter"},
            {"ts": "100.4", "user": "U1", "text": "follow up"},
            {"ts": "100.9", "user": "U1", "text": "too late"}
        ]})),
        "users.conversations" => {
            if !params.contains_key("cursor") {
                ok(
                    json!({"channels": [{"id": "C1", "name": "general"}, {"id": "G1", "name": "secret", "is_private": true}], "response_metadata": {"next_cursor": "next"}}),
                )
            } else {
                ok(
                    json!({"channels": [{"id": "C2", "name": "dev"}], "response_metadata": {"next_cursor": ""}}),
                )
            }
        }
        "files.getUploadURLExternal" => {
            ok(json!({"upload_url": format!("{}/upload/F9", origin_of(request)), "file_id": "F9"}))
        }
        _ if request.path == "/upload/F9" => Reply::bytes(200, b"OK"),
        _ if request.path == "/files/a.bin" => {
            Reply::bytes(200, b"file bytes").header("Content-Type", "application/octet-stream")
        }
        _ if request.path == "/files/hop" => {
            Reply::bytes(302, b"").header("Location", "https://evil.example/x")
        }
        _ => Reply::json(404, json!({"ok": false, "error": "unknown_method"})),
    }
}

fn origin_of(request: &Request) -> String {
    format!("http://{}", request.header("host").unwrap_or("127.0.0.1"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identify_post_edit_react_and_errors() {
    let mock = Mock::start(slack_server).await;
    let adapter = adapter(&mock);
    let identity = adapter.identify().await.unwrap();
    assert_eq!(
        (
            identity.workspace_id.as_str(),
            identity.workspace_name.as_str(),
            identity.bot_user_id.as_str(),
            identity.app_id.as_str()
        ),
        ("T1", "Acme", "UBOT", "A1")
    );
    assert!(
        identity.missing_scopes.contains(&"files:write".to_string())
            && !identity.missing_scopes.contains(&"chat:write".to_string())
    );

    let body = MessageBody {
        text: "**go** <@U1>".into(),
        buttons: Some(vec![MessageButton {
            action: ButtonAction::Decline,
            token: "t1".into(),
            label: "No".into(),
            style: Some(ButtonStyle::Danger),
        }]),
        embeds: None,
    };
    assert_eq!(adapter.post(&target(), &body).await.unwrap(), "200.5");
    let post = mock
        .requests()
        .into_iter()
        .find(|r| r.path == "/api/chat.postMessage")
        .unwrap();
    assert_eq!(post.header("authorization"), Some("Bearer xoxb-test"));
    let sent = form(&post);
    assert_eq!(
        (
            sent["channel"].as_str(),
            sent["thread_ts"].as_str(),
            sent["unfurl_links"].as_str()
        ),
        ("C1", "100.1", "false")
    );
    assert_eq!(sent["text"], "*go* &lt;@U1&gt;");
    let blocks: Value = serde_json::from_str(&sent["blocks"]).unwrap();
    assert_eq!(blocks[1]["elements"][0]["action_id"], "codebot_decline");
    assert_eq!(blocks[1]["elements"][0]["style"], "danger");
    assert_eq!(blocks[1]["elements"][0]["value"], "t1");

    // the ignored reaction errors
    adapter
        .react(&target(), "200.5", StatusReaction::Done, true)
        .await
        .unwrap();
    adapter
        .react(&target(), "200.5", StatusReaction::Done, false)
        .await
        .unwrap();
    adapter.add_emoji(&target(), "200.5", "tada").await.unwrap();
    assert_eq!(
        form(
            &mock
                .requests()
                .into_iter()
                .find(|r| r.path == "/api/reactions.add")
                .unwrap()
        )["name"],
        "white_check_mark"
    );

    // an answer replaces the progress message
    assert_eq!(
        adapter
            .post_answer(&target(), "done", Some("200.5"))
            .await
            .unwrap(),
        "200.5"
    );
    let update = mock
        .requests()
        .into_iter()
        .find(|r| r.path == "/api/chat.update")
        .unwrap();
    assert_eq!(
        (
            form(&update)["text"].as_str(),
            form(&update)["blocks"].as_str()
        ),
        ("done", "[]")
    );
    assert_eq!(adapter.mention("U1"), "\u{E000}@U1\u{E000}");
    assert_eq!(adapter.mention("bob"), "bob");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rate_limits_retry_and_auth_errors_end_the_connection() {
    let calls = Arc::new(Mutex::new(0));
    let seen = Arc::clone(&calls);
    let mock = Mock::start(move |request| match request.path.as_str() {
        "/api/chat.postMessage" => {
            let mut n = seen.lock().unwrap();
            *n += 1;
            if *n == 1 {
                Reply::bytes(429, b"").header("Retry-After", "3")
            } else {
                ok(json!({"ts": "1.1"}))
            }
        }
        "/api/chat.delete" => failed("token_revoked"),
        "/api/chat.update" => failed("message_not_found"),
        _ => slack_server(request),
    })
    .await;
    let adapter = adapter(&mock);
    assert_eq!(
        adapter
            .post(&target(), &MessageBody::text("x"))
            .await
            .unwrap(),
        "1.1"
    );
    assert_eq!(*calls.lock().unwrap(), 2);
    let error = adapter.remove(&target(), "1.1").await.unwrap_err();
    assert_eq!(
        error,
        AdapterError::Connection(ConnectionState::InvalidToken)
    );
    let error = adapter
        .edit(&target(), "1.1", &MessageBody::text("y"))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        AdapterError::Slack {
            method: "chat.update".into(),
            code: "message_not_found".into()
        }
    );
}

fn long_thread_server(request: &Request) -> Reply {
    if request.path != "/api/conversations.replies" {
        return slack_server(request);
    }
    let first = form(request)
        .get("cursor")
        .and_then(|cursor| cursor.parse::<usize>().ok())
        .unwrap_or(0);
    let last = (first + 100).min(250);
    let messages: Vec<Value> = (first..last)
        .map(|i| json!({"ts": format!("{}.5", 1000 + i), "user": "U1", "text": format!("reply {i}")}))
        .collect();
    let next = if last < 250 {
        last.to_string()
    } else {
        String::new()
    };
    ok(json!({"messages": messages, "response_metadata": {"next_cursor": next}}))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_history_of_a_long_thread_has_its_newest_messages() {
    let mock = Mock::start(long_thread_server).await;
    let adapter = adapter(&mock);
    adapter.identify().await.unwrap();
    let entries = adapter
        .history("C1", "1000.5", None, "2000.5")
        .await
        .unwrap();
    assert_eq!(entries.len(), 100);
    assert_eq!(entries[0].text, "reply 150");
    assert_eq!(entries[99].text, "reply 249");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_names_places_and_uploads() {
    let mock = Mock::start(slack_server).await;
    let adapter = adapter(&mock);
    adapter.identify().await.unwrap();

    let entries = adapter
        .history("C1", "100.1", Some("100.0"), "100.5")
        .await
        .unwrap();
    assert_eq!(
        entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        vec!["100.1", "100.4"],
        "no bot posts, nothing after the cut"
    );
    assert_eq!(
        entries[0].author_name, "Ann  Lee",
        "the author name is only trimmed; mention names collapse spaces"
    );
    assert_eq!(
        entries[0].text, "question  and @Ann Lee",
        "the bot mention goes, the other mention gets the name"
    );
    assert_eq!(entries[0].sent_at, "1970-01-01T00:01:40.100Z");

    let recent = adapter
        .recent("C1", Some("100.1"), 10, &HistoryFilter::default())
        .await
        .unwrap();
    assert_eq!(recent.messages.len(), 5);
    assert_eq!(recent.messages[1].author_name, "CodeBot");
    assert_eq!(recent.messages[2].author_name, "a bot (bot)");
    assert_eq!(adapter.place_name("C1").await.unwrap(), "#general");
    assert_eq!(
        adapter.author_name("U404").await.unwrap(),
        "U404",
        "an unknown user keeps its id"
    );

    let places = adapter.places().await.unwrap();
    assert_eq!(
        places
            .places
            .iter()
            .map(|p| (p.name.as_str(), p.kind))
            .collect::<Vec<_>>(),
        vec![
            ("#general", PlaceKind::Channel),
            ("#secret", PlaceKind::Private),
            ("#dev", PlaceKind::Channel)
        ]
    );

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.txt");
    std::fs::write(&path, b"report").unwrap();
    let empty = dir.path().join("empty.txt");
    std::fs::write(&empty, b"").unwrap();
    let files = [
        AnswerFile {
            name: "report.txt".into(),
            path: path.to_string_lossy().into_owned(),
            mime_type: "text/plain".into(),
        },
        AnswerFile {
            name: "empty.txt".into(),
            path: empty.to_string_lossy().into_owned(),
            mime_type: "text/plain".into(),
        },
    ];
    let result = adapter.upload(&target(), &files).await.unwrap();
    assert_eq!(result.skipped, vec!["empty.txt".to_string()]);
    let requests = mock.requests();
    let ticket = form(
        requests
            .iter()
            .find(|r| r.path == "/api/files.getUploadURLExternal")
            .unwrap(),
    );
    assert_eq!(
        (ticket["filename"].as_str(), ticket["length"].as_str()),
        ("report.txt", "6")
    );
    assert_eq!(
        requests
            .iter()
            .find(|r| r.path == "/upload/F9")
            .unwrap()
            .body,
        b"report"
    );
    let complete = form(
        requests
            .iter()
            .find(|r| r.path == "/api/files.completeUploadExternal")
            .unwrap(),
    );
    assert_eq!(complete["files"], r#"[{"id":"F9","title":"report.txt"}]"#);
    assert_eq!(complete["thread_ts"], "100.1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn downloads_use_the_token_and_refuse_foreign_redirects() {
    let mock = Mock::start(slack_server).await;
    let adapter = adapter(&mock);
    let dir = tempfile::tempdir().unwrap();
    let file = |url: String| InboundFile {
        id: "F".into(),
        name: "a".into(),
        mime_type: "x/y".into(),
        size: 1,
        url,
        path: None,
    };
    let saved = dir.path().join("a.bin");
    adapter
        .download(&file(format!("{}/files/a.bin", mock.origin)), &saved, 100)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&saved).unwrap(), b"file bytes");
    let request = mock
        .requests()
        .into_iter()
        .find(|r| r.path == "/files/a.bin")
        .unwrap();
    assert_eq!(request.header("authorization"), Some("Bearer xoxb-test"));
    let too_big = dir.path().join("big.bin");
    let error = adapter
        .download(&file(format!("{}/files/a.bin", mock.origin)), &too_big, 3)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        AdapterError::Slack {
            method: "files.download".into(),
            code: "too_large".into()
        }
    );
    assert!(!too_big.exists(), "a partial file is removed");
    let error = adapter
        .download(
            &file(format!("{}/files/hop", mock.origin)),
            &dir.path().join("h"),
            100,
        )
        .await
        .unwrap_err();
    assert_eq!(
        error,
        AdapterError::Slack {
            method: "files.download".into(),
            code: "untrusted_file_url".into()
        }
    );
    let error = adapter
        .download(
            &file("https://evil.example/a".into()),
            &dir.path().join("e"),
            100,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, AdapterError::Slack { ref code, .. } if code == "untrusted_file_url"));
}

fn identity() -> ConnectionIdentity {
    ConnectionIdentity {
        workspace_id: "T1".into(),
        workspace_name: "Acme".into(),
        bot_user_id: "UBOT".into(),
        app_id: "A1".into(),
        missing_scopes: Vec::new(),
    }
}

struct NoTelegram;

#[async_trait::async_trait]
impl codebot_messaging::telegram::gateway::TelegramGateway for NoTelegram {
    fn available(&self) -> bool {
        false
    }
    async fn call(
        &self,
        _b: &str,
        _m: &str,
        _p: Value,
    ) -> AdapterResult<codebot_messaging::telegram::gateway::TelegramCallResult> {
        Err(AdapterError::other("no telegram"))
    }
    async fn download(&self, _t: &str, _d: &std::path::Path, _m: u64) -> AdapterResult<()> {
        Err(AdapterError::other("no telegram"))
    }
    async fn upload(&self, _t: &str, _p: &std::path::Path) -> AdapterResult<i64> {
        Err(AdapterError::other("no telegram"))
    }
}

struct NoDiscord;

#[async_trait::async_trait]
impl codebot_messaging::discord::api::DiscordApi for NoDiscord {
    async fn call(
        &self,
        _r: codebot_messaging::discord::api::DiscordApiRequest,
        _f: Option<codebot_messaging::discord::api::DiscordUploadFile>,
    ) -> AdapterResult<Value> {
        Err(AdapterError::other("no discord"))
    }
}

fn event_delivery(body: Value) -> IngressDelivery {
    IngressDelivery::Slack {
        kind: SlackDeliveryKind::Events,
        retry_num: None,
        body: body.to_string().into_bytes(),
    }
}

#[tokio::test]
async fn the_events_transport_filters_dedups_and_reports() {
    let ingress = Arc::new(LocalIngress::new(Arc::new(NoTelegram), Arc::new(NoDiscord)));
    let shared: Arc<dyn Ingress> = ingress.clone();
    let transport = SlackEventsTransport::new(identity(), shared);
    assert_eq!(
        transport.deliver(event_delivery(json!({}))).await.status,
        503,
        "not started"
    );
    let sink = Arc::new(RecordingSink::default());
    transport.start(sink.clone());
    assert_eq!(ingress.holders(Platform::Slack), 1);
    assert_eq!(
        sink.states.lock().unwrap().last(),
        Some(&ConnectionState::Connected)
    );
    ingress.set_linked(
        Platform::Slack,
        Some(["T9".to_string()].into_iter().collect()),
    );
    assert_eq!(
        sink.states.lock().unwrap().last(),
        Some(&ConnectionState::NotLinked)
    );
    ingress.set_linked(Platform::Slack, None);

    let mention = json!({"type": "event_callback", "api_app_id": "A1", "team_id": "T1", "event_id": "Ev1",
        "event": {"type": "app_mention", "channel": "C1", "ts": "5.5", "user": "U1", "text": "<@UBOT> do it"}});
    assert_eq!(
        transport
            .deliver(event_delivery(mention.clone()))
            .await
            .status,
        200
    );
    assert_eq!(
        transport
            .deliver(event_delivery(mention.clone()))
            .await
            .status,
        200
    );
    assert_eq!(
        sink.messages.lock().unwrap().len(),
        1,
        "the same event id is taken once"
    );
    assert_eq!(sink.messages.lock().unwrap()[0].text, "do it");
    let mut other_app = mention.clone();
    other_app["api_app_id"] = json!("A2");
    other_app["event_id"] = json!("Ev2");
    assert_eq!(
        transport.deliver(event_delivery(other_app)).await.status,
        404
    );
    assert_eq!(
        transport
            .deliver(IngressDelivery::Slack {
                kind: SlackDeliveryKind::Events,
                retry_num: None,
                body: b"nope".to_vec()
            })
            .await
            .status,
        400
    );

    let created = json!({"type": "event_callback", "api_app_id": "A1", "event_id": "Ev3", "event": {"type": "channel_created", "channel": {"id": "C7"}}});
    transport.deliver(event_delivery(created)).await;
    assert_eq!(sink.created.lock().unwrap().clone(), vec!["C7".to_string()]);

    let click = json!({"type": "block_actions", "api_app_id": "A1", "team": {"id": "T1"}, "user": {"id": "U1"}, "channel": {"id": "C1"},
        "message": {"ts": "9.9"}, "actions": [{"action_id": "codebot_accept", "value": "tok"}]});
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("payload", &click.to_string())
        .finish()
        .into_bytes();
    let answer = transport
        .deliver(IngressDelivery::Slack {
            kind: SlackDeliveryKind::Interactivity,
            retry_num: None,
            body,
        })
        .await;
    assert_eq!(answer.status, 200);
    assert!(matches!(
        sink.actions.lock().unwrap()[0],
        InboundAction::Approval {
            decision: Decision::Accept,
            ..
        }
    ));

    let revoked = json!({"type": "event_callback", "api_app_id": "A1", "event_id": "Ev4", "event": {"type": "tokens_revoked"}});
    transport.deliver(event_delivery(revoked)).await;
    assert_eq!(
        sink.states.lock().unwrap().last(),
        Some(&ConnectionState::InvalidToken)
    );
    transport.stop().await;
    assert_eq!(ingress.holders(Platform::Slack), 0);
    assert_eq!(
        transport.deliver(event_delivery(json!({}))).await.status,
        503
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn socket_mode_acknowledges_envelopes_and_delivers_events() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!("ws://{}", listener.local_addr().unwrap());
    let api = Mock::start(move |request| match request.path.as_str() {
        "/api/apps.connections.open"
            if request.header("authorization") == Some("Bearer xapp-1") =>
        {
            ok(json!({"url": ws_url}))
        }
        "/api/apps.connections.open" => failed("invalid_auth"),
        _ => failed("unknown"),
    })
    .await;

    let acks: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = Arc::clone(&acks);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let send = |value: Value| Message::text(value.to_string());
        socket
            .send(send(json!({"type": "hello", "num_connections": 1})))
            .await
            .unwrap();
        let mention = json!({"type": "event_callback", "api_app_id": "A1", "team_id": "T1", "event_id": "EvS",
            "event": {"type": "app_mention", "channel": "C1", "ts": "5.5", "user": "U1", "text": "<@UBOT> via socket"}});
        socket
            .send(send(
                json!({"type": "events_api", "envelope_id": "env-1", "payload": mention}),
            ))
            .await
            .unwrap();
        let click = json!({"type": "block_actions", "api_app_id": "A1", "team": {"id": "T1"}, "user": {"id": "U1"}, "channel": {"id": "C1"},
            "message": {"ts": "9.9"}, "actions": [{"action_id": "codebot_stop", "value": "tok"}]});
        socket
            .send(send(
                json!({"type": "interactive", "envelope_id": "env-2", "payload": click}),
            ))
            .await
            .unwrap();
        while let Some(Ok(frame)) = socket.next().await {
            if let Message::Text(text) = frame {
                let value: Value = serde_json::from_str(text.as_str()).unwrap();
                log.lock()
                    .unwrap()
                    .push(value["envelope_id"].as_str().unwrap_or("").to_string());
            }
        }
    });

    let ingress = Arc::new(LocalIngress::new(Arc::new(NoTelegram), Arc::new(NoDiscord)));
    let shared: Arc<dyn Ingress> = ingress.clone();
    let transport = Arc::new(SlackEventsTransport::new(identity(), shared));
    let sink = Arc::new(RecordingSink::default());
    transport.start(sink.clone());
    let states: Arc<Mutex<Vec<IngressState>>> = Arc::default();
    let log = Arc::clone(&states);
    let client = SlackSocketMode::new(
        "xapp-1",
        transport.clone(),
        Arc::new(move |s| log.lock().unwrap().push(s)),
        SocketModeOptions {
            api_origin: api.origin.clone(),
            retry_delay: Duration::from_millis(50),
            ..Default::default()
        },
    );
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let run = tokio::spawn(async move { client.run(cancel).await });
    assert!(
        wait_for(|| !sink.messages.lock().unwrap().is_empty()
            && !sink.actions.lock().unwrap().is_empty())
        .await
    );
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap();
    server.abort();
    assert_eq!(sink.messages.lock().unwrap()[0].text, "via socket");
    assert!(matches!(
        sink.actions.lock().unwrap()[0],
        InboundAction::Stop { .. }
    ));
    assert_eq!(
        acks.lock().unwrap().clone(),
        vec!["env-1".to_string(), "env-2".to_string()]
    );
    assert!(states.lock().unwrap().contains(&IngressState::Online));

    // a refused app token ends the client at once
    let refused = SlackSocketMode::new(
        "xapp-bad",
        transport.clone(),
        Arc::new(|_| {}),
        SocketModeOptions {
            api_origin: api.origin.clone(),
            retry_delay: Duration::from_millis(10),
            ..Default::default()
        },
    );
    tokio::time::timeout(
        Duration::from_secs(5),
        refused.run(CancellationToken::new()),
    )
    .await
    .expect("returns by itself");
}

/// A transport that drops what it gets.
struct Dropped;

#[async_trait::async_trait]
impl MessagingTransport for Dropped {
    fn start(&self, _sink: Arc<dyn TransportSink>) {}
    async fn stop(&self) {}
    async fn deliver(&self, _delivery: IngressDelivery) -> IngressAnswer {
        IngressAnswer::OK
    }
}

/// A Socket Mode connection is pinged; one whose pong does not come in time (a half-open link after sleep or a
/// network change: nothing comes in and nothing goes out, and no close either) is replaced by a new connection,
/// while one that answers is kept. As the app's relay socket (`signal-ingress.ts`), with short timings here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn socket_mode_replaces_a_connection_whose_pong_does_not_come() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!("ws://{}", listener.local_addr().unwrap());
    let opens = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&opens);
    let api = Mock::start(move |request| match request.path.as_str() {
        "/api/apps.connections.open" => {
            counted.fetch_add(1, Ordering::SeqCst);
            ok(json!({"url": ws_url}))
        }
        _ => failed("unknown"),
    })
    .await;
    // The opens when the first connection had answered three pings; the pings the second one answered.
    let opens_while_answered = Arc::new(AtomicUsize::new(usize::MAX));
    let second_pings = Arc::new(AtomicUsize::new(0));
    let (seen_opens, answered, pings) = (
        Arc::clone(&opens),
        Arc::clone(&opens_while_answered),
        Arc::clone(&second_pings),
    );
    let server = tokio::spawn(async move {
        let mut silent = Vec::new();
        for connection in 0..2 {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            socket
                .send(Message::text(json!({"type": "hello"}).to_string()))
                .await
                .unwrap();
            if connection == 0 {
                let mut answered_pings = 0;
                while answered_pings < 3 {
                    match socket.next().await {
                        Some(Ok(Message::Ping(payload))) => {
                            answered_pings += 1;
                            socket.send(Message::Pong(payload)).await.unwrap();
                        }
                        Some(Ok(_)) => {}
                        other => panic!("the first connection ended while it answered: {other:?}"),
                    }
                }
                answered.store(seen_opens.load(Ordering::SeqCst), Ordering::SeqCst);
                // silent from now on: never read, never write, keep the TCP connection open
                silent.push(socket);
            } else {
                let pings = Arc::clone(&pings);
                tokio::spawn(async move {
                    while let Some(Ok(frame)) = socket.next().await {
                        if let Message::Ping(payload) = frame {
                            pings.fetch_add(1, Ordering::SeqCst);
                            if socket.send(Message::Pong(payload)).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        }
        silent
    });
    let states: Arc<Mutex<Vec<IngressState>>> = Arc::default();
    let log = Arc::clone(&states);
    let client = SlackSocketMode::new(
        "xapp-1",
        Arc::new(Dropped),
        Arc::new(move |state| log.lock().unwrap().push(state)),
        SocketModeOptions {
            api_origin: api.origin.clone(),
            retry_delay: Duration::from_millis(20),
            max_retry_delay: Duration::from_millis(100),
            ping_interval: Duration::from_millis(100),
            pong_timeout: Duration::from_millis(150),
        },
    );
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let run = tokio::spawn(async move { client.run(cancel).await });
    assert!(
        wait_for(|| opens.load(Ordering::SeqCst) >= 2).await,
        "a connection without pongs was kept"
    );
    assert_eq!(
        opens_while_answered.load(Ordering::SeqCst),
        1,
        "a connection that answered its pings was replaced"
    );
    // The new connection answers: it is kept over several pings.
    assert!(wait_for(|| second_pings.load(Ordering::SeqCst) >= 4).await);
    assert_eq!(opens.load(Ordering::SeqCst), 2);
    stop.cancel();
    let ended = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("the client stops when cancelled")
        .unwrap();
    assert_eq!(ended, ClientEnd::Cancelled);
    server.abort();
    assert_eq!(
        states.lock().unwrap().clone(),
        vec![
            IngressState::Connecting,
            IngressState::Online,
            IngressState::Unavailable,
            IngressState::Connecting,
            IngressState::Online,
            IngressState::Unavailable,
        ]
    );
}

/// The default timings are the relay socket's: a ping every 30 s, 10 s for its pong.
#[test]
fn socket_mode_pings_as_the_relay_socket_does() {
    let options = SocketModeOptions::default();
    assert_eq!(
        (options.ping_interval, options.pong_timeout),
        (Duration::from_secs(30), Duration::from_secs(10))
    );
}
