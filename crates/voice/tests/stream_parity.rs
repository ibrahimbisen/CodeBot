//! The Scribe stream against the TypeScript code (VOICE-B): `tests/fixtures/ts-stream.json`, recorded by
//! `tests/ts/record-stream.ts` from `ScribeRealtimeSession` and the stream part of `VoiceTranscriptionService`. Each
//! step runs on fake sockets and tokio's paused clock; after each step the frames, closes, promises, text events and
//! errors must be the recorded ones.
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use codebot_voice::error::VoiceError;
use codebot_voice::events::{self, Events};
use codebot_voice::js;
use codebot_voice::prefs::{ApiKeyStore, VoicePreferenceStore};
use codebot_voice::stream::{Endpoints, OpenSocket, ScribeSession, SocketEvents, StreamService, StreamSocket};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/ts-stream.json")).expect("fixture")
}

fn audio(length: u64) -> Vec<u8> {
    (0..length).map(|index| (index % 251) as u8).collect()
}

fn failure(error: &VoiceError) -> Value {
    json!({ "error": error.message, "reference": error.reference })
}

fn rejected(error: &VoiceError) -> Value {
    json!({ "state": "rejected", "error": error.message, "reference": error.reference })
}

fn summarize(text: &str) -> Value {
    if js::length(text) > 300 {
        json!({ "$length": js::length(text), "$start": js::slice_units(text, 20) })
    } else {
        json!(text)
    }
}

#[derive(Default)]
struct SocketLog {
    url: String,
    api_key: String,
    sent: Vec<String>,
    closes: u64,
}

struct FakeSocket(Arc<Mutex<SocketLog>>);

impl StreamSocket for FakeSocket {
    fn send(&self, text: String) {
        self.0.lock().unwrap().sent.push(text);
    }

    fn close(&self) {
        self.0.lock().unwrap().closes += 1;
    }
}

type Opened = Arc<Mutex<Vec<(Arc<Mutex<SocketLog>>, Arc<SocketEvents>)>>>;

fn opener(opened: &Opened) -> OpenSocket {
    let opened = Arc::clone(opened);
    Arc::new(move |url: &str, api_key: &str, events: SocketEvents| {
        let log = Arc::new(Mutex::new(SocketLog { url: url.into(), api_key: api_key.into(), ..SocketLog::default() }));
        opened.lock().unwrap().push((Arc::clone(&log), Arc::new(events)));
        Box::new(FakeSocket(log)) as Box<dyn StreamSocket>
    })
}

fn paused_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().expect("runtime")
}

async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

/// `{ state }` of a task that is still running or has settled.
async fn task_state<T: Send + 'static>(
    task: &mut Option<JoinHandle<Result<T, VoiceError>>>,
    done: &mut Option<Value>,
    value: impl Fn(T) -> Value,
) -> Value {
    if let Some(settled) = done {
        return settled.clone();
    }
    match task.as_ref() {
        Some(handle) if handle.is_finished() => {
            let outcome = task.take().expect("task").await.expect("join");
            let settled = match outcome {
                Ok(result) => json!({ "state": "resolved", "value": value(result) }),
                Err(error) => rejected(&error),
            };
            *done = Some(settled.clone());
            settled
        }
        _ => json!({ "state": "pending" }),
    }
}

fn ready_state(ready: &mut Option<oneshot::Receiver<Result<(), VoiceError>>>, done: &mut Option<Value>) -> Value {
    if let Some(settled) = done {
        return settled.clone();
    }
    let Some(receiver) = ready.as_mut() else { return json!({ "state": "pending" }) };
    match receiver.try_recv() {
        Ok(Ok(())) => *done = Some(json!({ "state": "resolved" })),
        Ok(Err(error)) => *done = Some(rejected(&error)),
        Err(_) => return json!({ "state": "pending" }),
    }
    done.clone().expect("settled")
}

#[test]
fn the_session_follows_typescript() {
    let all = fixture();
    let cases = all["session"].as_array().expect("session cases");
    assert!(cases.len() >= 30);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        paused_runtime().block_on(async {
            let opened: Opened = Arc::default();
            let texts: Arc<Mutex<Vec<String>>> = Arc::default();
            let sink = Arc::clone(&texts);
            let (session, ready) = ScribeSession::open(
                "wss://scribe.test/realtime?x=1",
                "key-1",
                &opener(&opened),
                Arc::new(move |text: String| sink.lock().unwrap().push(text)),
            );
            let (log, socket) = opened.lock().unwrap()[0].clone();
            {
                let log = log.lock().unwrap();
                assert_eq!(json!({ "url": log.url, "apiKey": log.api_key }), case["opened"], "{name}: opened");
            }
            let mut ready = Some(ready);
            let mut ready_done = None;
            let mut finish: Option<JoinHandle<Result<String, VoiceError>>> = None;
            let mut finish_done: Option<Value> = None;
            let mut finish_called = false;
            let (mut seen_sent, mut seen_texts) = (0, 0);
            for (index, (step, expected)) in
                case["steps"].as_array().unwrap().iter().zip(case["after"].as_array().unwrap()).enumerate()
            {
                let mut threw = Value::Null;
                if let Some(message) = step["message"].as_str() {
                    (socket.on_message)(message.to_owned());
                }
                if let Some(status) = step["reject"].as_u64() {
                    (socket.on_rejected)(status as u16);
                }
                if step["close"] == true {
                    (socket.on_close)();
                }
                if let Some(length) = step["append"].as_u64()
                    && let Err(error) = session.append(&audio(length))
                {
                    threw = failure(&error);
                }
                if step["finish"] == true {
                    let session = Arc::clone(&session);
                    finish = Some(tokio::spawn(async move { session.finish().await }));
                    finish_done = None;
                    finish_called = true;
                }
                if step["cancel"] == true {
                    session.cancel();
                }
                if let Some(ms) = step["advance"].as_u64() {
                    tokio::time::advance(Duration::from_millis(ms)).await;
                }
                settle().await;
                let (sent, closes) = {
                    let log = log.lock().unwrap();
                    (log.sent[seen_sent..].to_vec(), log.closes)
                };
                seen_sent += sent.len();
                let new_texts: Vec<String> = texts.lock().unwrap()[seen_texts..].to_vec();
                seen_texts += new_texts.len();
                let finish_state = if finish_called {
                    task_state(&mut finish, &mut finish_done, Value::String).await
                } else {
                    Value::Null
                };
                let actual = json!({
                    "sent": sent,
                    "closes": closes,
                    "texts": new_texts,
                    "text": session.text(),
                    "ready": ready_state(&mut ready, &mut ready_done),
                    "finish": finish_state,
                    "threw": threw,
                });
                assert_eq!(&actual, expected, "{name}: step {index} {step}");
            }
        });
    }
}

async fn finish_after_a_closed_segment(tail: &[u8]) -> (JoinHandle<Result<String, VoiceError>>, Arc<SocketEvents>) {
    let opened: Opened = Arc::default();
    let (session, _ready) =
        ScribeSession::open("wss://scribe.test/realtime?x=1", "key-1", &opener(&opened), Arc::new(|_: String| {}));
    let socket = Arc::clone(&opened.lock().unwrap()[0].1);
    (socket.on_message)(json!({ "message_type": "session_started" }).to_string());
    session.append(&audio(3_200)).unwrap();
    (socket.on_message)(json!({ "message_type": "committed_transcript", "text": "The first part." }).to_string());
    session.append(tail).unwrap();
    let finish = tokio::spawn(async move { session.finish().await });
    settle().await;
    (finish, socket)
}

#[test]
fn words_after_the_last_closed_segment_are_not_cut() {
    paused_runtime().block_on(async {
        let (finish, socket) = finish_after_a_closed_segment(&audio(3_200)).await;
        tokio::time::advance(Duration::from_secs(3)).await;
        settle().await;
        assert!(!finish.is_finished());
        (socket.on_message)(json!({ "message_type": "committed_transcript", "text": "And the end." }).to_string());
        assert_eq!(finish.await.unwrap().unwrap(), "The first part. And the end.");
    });
}

#[test]
fn a_connection_that_ends_before_the_last_words_gives_an_error() {
    paused_runtime().block_on(async {
        let (finish, socket) = finish_after_a_closed_segment(&audio(3_200)).await;
        (socket.on_close)();
        assert!(finish.await.unwrap().is_err());
    });
}

#[test]
fn silence_after_the_last_closed_segment_ends_soon() {
    paused_runtime().block_on(async {
        let (finish, _socket) = finish_after_a_closed_segment(&[0; 3_200]).await;
        tokio::time::advance(Duration::from_millis(1_500)).await;
        settle().await;
        assert!(finish.is_finished());
        assert_eq!(finish.await.unwrap().unwrap(), "The first part.");
    });
}

fn write_settings(folder: &std::path::Path, settings: &Value) -> Arc<VoicePreferenceStore> {
    let path = folder.join("voice-preference.json");
    let file = json!({ "version": 1, "modelId": settings["modelId"], "language": settings["language"] });
    std::fs::write(&path, file.to_string()).expect("settings file");
    let store = VoicePreferenceStore::new(path, Arc::new(|| "en".to_owned()));
    store.load().expect("load settings");
    let (loaded, saved) = store.get();
    assert!(saved, "the settings file was not accepted");
    assert_eq!((loaded.model_id.as_str(), loaded.language.as_str()), (settings["modelId"].as_str().unwrap(), settings["language"].as_str().unwrap()));
    Arc::new(store)
}

#[test]
fn the_service_follows_typescript() {
    let all = fixture();
    for case in all["service"].as_array().expect("service cases") {
        let name = case["name"].as_str().expect("name");
        let folder = tempfile::tempdir().expect("temp folder");
        paused_runtime().block_on(async {
            let prefs = write_settings(folder.path(), &case["settings"]);
            let keys = Arc::new(ApiKeyStore::new(
                folder.path().join("voice-api-key.json"),
                Arc::new(codebot_services::FakeCipher { persist: true }),
            ));
            if let Some(key) = case["key"].as_str() {
                assert!(keys.set(Some(key.to_owned())).await.is_ok());
            }
            let events: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
            let sink = Arc::clone(&events);
            let opened: Opened = Arc::default();
            let service = Arc::new(
                StreamService::new(
                    keys,
                    prefs,
                    Events::to(Arc::new(move |event: &str, payload: Value| {
                        sink.lock().unwrap().push((event.to_owned(), payload));
                    })),
                    Endpoints::default(),
                )
                .with_opener(opener(&opened)),
            );
            let ids: Arc<Mutex<Vec<(String, u64)>>> = Arc::default();
            let id_of = |ids: &Arc<Mutex<Vec<(String, u64)>>>, number: u64| {
                ids.lock()
                    .unwrap()
                    .iter()
                    .find(|(_, known)| *known == number)
                    .map(|(id, _)| id.clone())
                    .unwrap_or_else(|| format!("unknown-{number}"))
            };
            type Call = (Option<JoinHandle<Result<Value, VoiceError>>>, Option<Value>);
            let mut calls: Vec<Call> = Vec::new();
            let mut starts = 0;
            let mut seen_events = 0;
            let mut seen_sent: Vec<usize> = Vec::new();
            for (index, (step, expected)) in
                case["steps"].as_array().unwrap().iter().zip(case["after"].as_array().unwrap()).enumerate()
            {
                let first_new = calls.len();
                if step["start"] == true {
                    starts += 1;
                    let (service, ids, number) = (Arc::clone(&service), Arc::clone(&ids), starts);
                    calls.push((
                        Some(tokio::spawn(async move {
                            let started = service.start().await?;
                            let id = started["streamId"].as_str().expect("stream id").to_owned();
                            ids.lock().unwrap().push((id, number));
                            Ok(json!({ "stream": number }))
                        })),
                        None,
                    ));
                }
                if let Some(append) = step.get("append") {
                    let id = id_of(&ids, append["stream"].as_u64().unwrap());
                    let input = json!({ "streamId": id, "pcm": { "$bytes": STANDARD.encode(audio(append["bytes"].as_u64().unwrap())) } });
                    let service = Arc::clone(&service);
                    calls.push((Some(tokio::spawn(async move { service.append(&input).await })), None));
                }
                if let Some(many) = step.get("appendMany") {
                    let id = id_of(&ids, many["stream"].as_u64().unwrap());
                    let input = json!({ "streamId": id, "pcm": { "$bytes": STANDARD.encode(audio(many["bytes"].as_u64().unwrap())) } });
                    let mut failures = Vec::new();
                    for _ in 0..many["times"].as_u64().unwrap() {
                        if let Err(error) = service.append(&input).await {
                            failures.push(failure(&error));
                        }
                    }
                    calls.push((None, Some(json!({ "state": "resolved", "value": { "failures": failures } }))));
                }
                if let Some(number) = step["finish"].as_u64() {
                    let input = json!({ "streamId": id_of(&ids, number) });
                    let service = Arc::clone(&service);
                    calls.push((
                        Some(tokio::spawn(async move {
                            let finished = service.finish(&input).await?;
                            Ok(json!({ "text": summarize(finished["text"].as_str().expect("text")) }))
                        })),
                        None,
                    ));
                }
                if let Some(number) = step["cancel"].as_u64() {
                    let result = service.cancel(&json!({ "streamId": id_of(&ids, number) })).expect("cancel");
                    calls.push((None, Some(json!({ "state": "resolved", "value": result }))));
                }
                if let Some(socket) = step["socket"].as_u64() {
                    let events = Arc::clone(&opened.lock().unwrap()[socket as usize].1);
                    if let Some(message) = step["message"].as_str() {
                        (events.on_message)(message.to_owned());
                    }
                    if let Some(status) = step["reject"].as_u64() {
                        (events.on_rejected)(status as u16);
                    }
                    if step["close"] == true {
                        (events.on_close)();
                    }
                }
                if let Some(ms) = step["advance"].as_u64() {
                    tokio::time::advance(Duration::from_millis(ms)).await;
                }
                settle().await;
                let mut states = Vec::new();
                for (at, (task, done)) in calls.iter_mut().enumerate() {
                    let state = task_state(task, done, |value| value).await;
                    let pending = state["state"] == "pending";
                    states.push(if at >= first_new || !pending { state } else { Value::Null });
                }
                let new_events: Vec<Value> = events.lock().unwrap()[seen_events..]
                    .iter()
                    .map(|(event, payload)| {
                        assert_eq!(event, events::STREAM_TRANSCRIPT);
                        let id = payload["streamId"].as_str().unwrap();
                        let number = ids.lock().unwrap().iter().find(|(known, _)| known == id).map(|(_, n)| *n);
                        json!({ "stream": number.unwrap_or(starts), "text": summarize(payload["text"].as_str().unwrap()) })
                    })
                    .collect();
                seen_events = events.lock().unwrap().len();
                let sockets: Vec<Value> = opened
                    .lock()
                    .unwrap()
                    .iter()
                    .enumerate()
                    .map(|(at, (log, _))| {
                        let log = log.lock().unwrap();
                        if seen_sent.len() <= at {
                            seen_sent.push(0);
                        }
                        let sent: Vec<Value> = log.sent[seen_sent[at]..].iter().map(|text| summarize(text)).collect();
                        seen_sent[at] = log.sent.len();
                        json!({ "url": log.url, "apiKey": log.api_key, "sent": sent, "closes": log.closes })
                    })
                    .collect();
                let actual = json!({ "calls": states, "events": new_events, "sockets": sockets });
                assert_eq!(&actual, expected, "{name}: step {index} {step}");
            }
            service.end();
        });
    }
}
