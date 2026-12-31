//! The Telegram adapter, the Bot API gateway and the poller against a local mock of the Bot API.
mod common;

use async_trait::async_trait;
use codebot_messaging::discord::api::{DiscordApi, DiscordApiRequest, DiscordUploadFile};
use codebot_messaging::ingress::{Ingress, LocalIngress};
use codebot_messaging::telegram::adapter::TelegramAdapter;
use codebot_messaging::telegram::bot_api::{BotApiGateway, PollOptions, TelegramPoller};
use codebot_messaging::telegram::chats::TelegramChatState;
use codebot_messaging::telegram::gateway::{TelegramCallResult, TelegramGateway};
use codebot_messaging::telegram::transport::TelegramTransport;
use codebot_messaging::types::*;
use common::{Mock, RecordingSink, Reply, Request, wait_for};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

struct NoDiscord;

#[async_trait]
impl DiscordApi for NoDiscord {
    async fn call(
        &self,
        _request: DiscordApiRequest,
        _file: Option<DiscordUploadFile>,
    ) -> AdapterResult<Value> {
        Err(AdapterError::other("no discord"))
    }
}

fn ok(result: Value) -> Reply {
    Reply::json(200, json!({"ok": true, "result": result}))
}

fn telegram_server(request: &Request) -> Reply {
    let Some(rest) = request.path.strip_prefix("/bot123:abc/") else {
        if request.path == "/file/bot123:abc/docs/a.txt" {
            return Reply::bytes(200, b"hello file");
        }
        return Reply::json(
            404,
            json!({"ok": false, "error_code": 404, "description": "Not Found"}),
        );
    };
    match rest {
        "getMe" => ok(json!({"id": 123, "username": "mybot", "is_bot": true})),
        "sendMessage" => {
            let body = request.json();
            if body["parse_mode"] == "HTML"
                && body["text"].as_str().is_some_and(|t| t.contains("BADHTML"))
            {
                return Reply::json(
                    400,
                    json!({"ok": false, "error_code": 400, "description": "Bad Request: can't parse entities: Unsupported start tag"}),
                );
            }
            ok(json!({"message_id": 501}))
        }
        "editMessageText" => {
            if request.json()["text"]
                .as_str()
                .is_some_and(|t| t.contains("SAME"))
            {
                return Reply::json(
                    400,
                    json!({"ok": false, "error_code": 400, "description": "Bad Request: message is not modified"}),
                );
            }
            ok(json!(true))
        }
        "deleteMessage" | "setMessageReaction" | "answerCallbackQuery" => ok(json!(true)),
        "getFile" => ok(json!({"file_id": "F1", "file_size": 10, "file_path": "docs/a.txt"})),
        "sendDocument" => ok(json!({"message_id": 502})),
        "getUpdates" => {
            let first = request.json()["offset"] == 0;
            if first {
                return ok(json!([
                    {"update_id": 10, "message": {"message_id": 7, "date": 1_700_000_000, "chat": {"id": -100, "type": "supergroup", "title": "Team"},
                        "from": {"id": 5, "first_name": "Ana"}, "text": "@mybot hello", "entities": [{"type": "mention", "offset": 0, "length": 6}]}},
                    {"update_id": 11, "callback_query": {"id": "cq1", "from": {"id": 5}, "data": "s:tok",
                        "message": {"message_id": 9, "chat": {"id": -100, "type": "supergroup"}}}}
                ]));
            }
            std::thread::sleep(Duration::from_millis(40));
            ok(json!([]))
        }
        _ => Reply::json(
            404,
            json!({"ok": false, "error_code": 404, "description": "Not Found"}),
        ),
    }
}

fn adapter_over(gateway: Arc<dyn TelegramGateway>) -> (TelegramAdapter, Arc<LocalIngress>) {
    let ingress = Arc::new(LocalIngress::new(gateway, Arc::new(NoDiscord)));
    let state = Arc::new(TelegramChatState::new("Team", ""));
    let shared: Arc<dyn Ingress> = ingress.clone();
    (
        TelegramAdapter::new(shared, "123", "-100", state, Arc::new(|_| {})),
        ingress,
    )
}

fn target() -> MessageTarget {
    MessageTarget {
        platform_channel_id: "-100".into(),
        reply_thread_id: Some("7:7".into()),
    }
}

fn calls(mock: &Mock, method: &str) -> Vec<Request> {
    let suffix = format!("/{method}");
    mock.requests()
        .into_iter()
        .filter(|r| r.path.ends_with(&suffix))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_adapter_posts_edits_reacts_and_reads_files_through_the_bot_api() {
    let mock = Mock::start(telegram_server).await;
    let (adapter, ingress) = adapter_over(Arc::new(BotApiGateway::new(&mock.origin, "123:abc")));

    let identity = adapter.identify().await.unwrap();
    assert_eq!(
        (
            identity.workspace_id.as_str(),
            identity.workspace_name.as_str(),
            identity.bot_user_id.as_str()
        ),
        ("-100", "Team", "123")
    );
    assert_eq!(
        ingress.holders(Platform::Telegram),
        0,
        "the hold taken for getMe was given back"
    );

    let body = MessageBody {
        text: "**hi** <b>".into(),
        buttons: Some(vec![MessageButton {
            action: ButtonAction::Accept,
            token: "tok".into(),
            label: "Yes".into(),
            style: None,
        }]),
        embeds: None,
    };
    assert_eq!(adapter.post(&target(), &body).await.unwrap(), "501");
    let sent = calls(&mock, "sendMessage")[0].json();
    assert_eq!(sent["chat_id"], -100);
    assert_eq!(sent["text"], "<b>hi</b> &lt;b&gt;");
    assert_eq!(sent["parse_mode"], "HTML");
    assert_eq!(
        sent["reply_markup"]["inline_keyboard"][0][0]["callback_data"],
        "a:tok"
    );
    assert_eq!(sent["reply_parameters"]["message_id"], 7);

    // "message is not modified" is not a failure
    adapter
        .edit(&target(), "501", &MessageBody::text("SAME"))
        .await
        .unwrap();
    adapter
        .react(&target(), "501", StatusReaction::Received, true)
        .await
        .unwrap();
    assert_eq!(calls(&mock, "setMessageReaction").len(), 1);

    // the plain-text retry when Telegram refuses the HTML
    let id = adapter
        .post_answer(&target(), "BADHTML text", None)
        .await
        .unwrap();
    assert_eq!(id, "501");
    let sends = calls(&mock, "sendMessage");
    assert_eq!(sends.len(), 3);
    assert_eq!(sends[2].json().get("parse_mode"), None);

    // a file in, a file out
    let dir = tempfile::tempdir().unwrap();
    let inbound = InboundFile {
        id: "F1".into(),
        name: "a.txt".into(),
        mime_type: "text/plain".into(),
        size: 10,
        url: "F1".into(),
        path: None,
    };
    let saved = dir.path().join("a.txt");
    adapter.download(&inbound, &saved, 1_000).await.unwrap();
    assert_eq!(std::fs::read(&saved).unwrap(), b"hello file");
    let outbound = dir.path().join("out.txt");
    std::fs::write(&outbound, b"report body").unwrap();
    let result = adapter
        .upload(
            &target(),
            &[AnswerFile {
                name: "out.txt".into(),
                path: outbound.to_string_lossy().into_owned(),
                mime_type: "text/plain".into(),
            }],
        )
        .await
        .unwrap();
    assert!(result.skipped.is_empty(), "{result:?}");
    let document = calls(&mock, "sendDocument").pop().unwrap();
    let text = document.text();
    assert!(
        document
            .header("content-type")
            .unwrap()
            .starts_with("multipart/form-data")
    );
    assert!(
        text.contains("report body") && text.contains("out.txt") && text.contains("chat_id"),
        "{text}"
    );
}

struct Flaky {
    calls: Mutex<u32>,
}

#[async_trait]
impl TelegramGateway for Flaky {
    fn available(&self) -> bool {
        true
    }
    async fn call(
        &self,
        _bot: &str,
        _method: &str,
        _params: Value,
    ) -> AdapterResult<TelegramCallResult> {
        let mut calls = self.calls.lock().unwrap();
        *calls += 1;
        if *calls <= 2 {
            return Err(AdapterError::Telegram {
                error_code: 429,
                description: "Too Many Requests".into(),
                retry_after: Some(7),
            });
        }
        Ok(TelegramCallResult {
            message_id: Some(9),
            ..TelegramCallResult::default()
        })
    }
    async fn download(&self, _t: &str, _d: &Path, _m: u64) -> AdapterResult<()> {
        Ok(())
    }
    async fn upload(&self, _t: &str, _p: &Path) -> AdapterResult<i64> {
        Ok(1)
    }
}

#[tokio::test(start_paused = true)]
async fn rate_limits_wait_for_retry_after_and_say_so_when_long() {
    let flaky = Arc::new(Flaky {
        calls: Mutex::new(0),
    });
    let notices: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = Arc::clone(&notices);
    let ingress: Arc<dyn Ingress> = Arc::new(LocalIngress::new(flaky.clone(), Arc::new(NoDiscord)));
    let state = Arc::new(TelegramChatState::new("Team", "bot"));
    let adapter = TelegramAdapter::new(
        ingress,
        "123",
        "-100",
        state,
        Arc::new(move |at| log.lock().unwrap().push(at)),
    );
    let started = tokio::time::Instant::now();
    assert_eq!(
        adapter
            .post(&target(), &MessageBody::text("x"))
            .await
            .unwrap(),
        "9"
    );
    assert_eq!(*flaky.calls.lock().unwrap(), 3);
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(14),
        "two waits of 7 s"
    );
    assert_eq!(
        notices.lock().unwrap().len(),
        2,
        "each wait above 5 s is reported"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_poller_hands_updates_to_the_transport() {
    let mock = Mock::start(telegram_server).await;
    let gateway = Arc::new(BotApiGateway::new(&mock.origin, "123:abc"));
    let ingress: Arc<dyn Ingress> =
        Arc::new(LocalIngress::new(gateway.clone(), Arc::new(NoDiscord)));
    let state = Arc::new(TelegramChatState::new("Team", "mybot"));
    let identity = ConnectionIdentity {
        workspace_id: "-100".into(),
        workspace_name: "Team".into(),
        bot_user_id: "123".into(),
        app_id: "123".into(),
        missing_scopes: Vec::new(),
    };
    let transport = Arc::new(TelegramTransport::new(identity, ingress, state, "-100"));
    let sink = Arc::new(RecordingSink::default());
    transport.start(sink.clone());
    let cancel = CancellationToken::new();
    let poller = TelegramPoller::new(
        gateway,
        transport.clone(),
        PollOptions {
            long_poll_seconds: 0,
            retry_delay: Duration::from_millis(20),
            ..Default::default()
        },
    );
    let stop = cancel.clone();
    let run = tokio::spawn(poller.run(cancel));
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
    transport.stop().await;

    let message = sink.messages.lock().unwrap()[0].clone();
    assert_eq!(
        (
            message.text.as_str(),
            message.author_id.as_str(),
            message.thread_key.as_str()
        ),
        ("hello", "5", "7")
    );
    assert!(matches!(
        sink.actions.lock().unwrap()[0],
        InboundAction::Stop { .. }
    ));
    // the button press was answered, and the next poll asked for the updates after the last one
    assert_eq!(calls(&mock, "answerCallbackQuery").len(), 1);
    let polls = calls(&mock, "getUpdates");
    assert!(
        polls.iter().any(|p| p.json()["offset"] == 12),
        "{:?}",
        polls
            .iter()
            .map(|p| p.json()["offset"].clone())
            .collect::<Vec<_>>()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mention_in_a_status_post_links_the_user() {
    let mock = Mock::start(telegram_server).await;
    let (adapter, _ingress) = adapter_over(Arc::new(BotApiGateway::new(&mock.origin, "123:abc")));
    let text = format!("Waiting for {} to approve.", adapter.mention("42"));
    assert_eq!(text, "Waiting for @42 to approve.");
    adapter.post(&target(), &MessageBody::text(&text)).await.unwrap();
    let sent = calls(&mock, "sendMessage")[0].json();
    assert_eq!(sent["text"], "Waiting for <a href=\"tg://user?id=42\">42</a> to approve.");
    assert_eq!(adapter.mention("bob"), "bob");
}

struct LateTransport {
    refusals: Mutex<usize>,
    updates: Mutex<Vec<(i64, u16)>>,
}

#[async_trait]
impl MessagingTransport for LateTransport {
    fn start(&self, _sink: Arc<dyn TransportSink>) {}
    async fn stop(&self) {}
    async fn deliver(&self, delivery: IngressDelivery) -> IngressAnswer {
        let IngressDelivery::Telegram { body, .. } = delivery else {
            return IngressAnswer::status(400);
        };
        let id = serde_json::from_slice::<Value>(&body).unwrap()["update_id"]
            .as_i64()
            .unwrap();
        let mut refusals = self.refusals.lock().unwrap();
        let status = if id == 10 && *refusals > 0 {
            *refusals -= 1;
            503
        } else {
            200
        };
        self.updates.lock().unwrap().push((id, status));
        IngressAnswer::status(status)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_poller_keeps_an_update_until_it_is_taken() {
    let mock = Mock::start(|request| {
        let from = request.json()["offset"].as_i64().unwrap_or(0);
        std::thread::sleep(Duration::from_millis(10));
        let updates: Vec<Value> = [10, 11]
            .into_iter()
            .filter(|id| *id >= from)
            .map(|id| json!({ "update_id": id }))
            .collect();
        Reply::json(200, json!({ "ok": true, "result": updates }))
    })
    .await;
    let transport = Arc::new(LateTransport {
        refusals: Mutex::new(2),
        updates: Mutex::default(),
    });
    let cancel = CancellationToken::new();
    let poller = TelegramPoller::new(
        Arc::new(BotApiGateway::new(&mock.origin, "123:abc")),
        transport.clone(),
        PollOptions {
            long_poll_seconds: 0,
            retry_delay: Duration::from_millis(20),
            ..Default::default()
        },
    );
    let run = tokio::spawn(poller.run(cancel.clone()));
    let polled = wait_for(|| {
        calls(&mock, "getUpdates")
            .iter()
            .any(|poll| poll.json()["offset"] == 12)
    })
    .await;
    cancel.cancel();
    run.await.unwrap();
    assert!(polled);
    assert_eq!(
        *transport.updates.lock().unwrap(),
        vec![(10, 503), (11, 200), (10, 503), (10, 200)]
    );
}
