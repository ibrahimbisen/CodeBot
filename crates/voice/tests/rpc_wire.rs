//! The voice channels through the bridge's real line protocol (`codebot_bridge::server::serve` with the registry of
//! `codebot_voice::register`), against `tests/fixtures/ts-handlers.json`, recorded by `tests/ts/record-handlers.ts`
//! from the real `voiceIpcHandlers` of Electron over the real services. Each call sends the recorded `wire` payload:
//! the JSON that the Tauri shim (`crates/tauri-shell/web/src/ipc-bytes.ts`, `encodeBytes`) makes of the renderer's
//! payload, with each `Uint8Array` as `{"$bytes": base64}`. The answer must be the recorded one in the same form
//! (`encodeBytes` of the Electron answer, which `decodeBytes` turns back into the same `Uint8Array`), or the same
//! error text with the same `data.reference`. The events, the requests to the mock server and the profile files must
//! match too. The mock (`tests/server_mock`) stands for Groq, the model downloads, cloud speech and a voice server.
mod server_mock;

use codebot_bridge::server::{Registry, ServerConfig, serve};
use codebot_voice::hostproc::HostCommand;
use codebot_voice::{Voice, VoiceConfig};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf};
use tokio_util::sync::CancellationToken;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/ts-handlers.json")).expect("fixture")
}

struct Client {
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    write: WriteHalf<DuplexStream>,
}

impl Client {
    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(30), self.lines.next_line())
            .await
            .expect("timeout")
            .unwrap()
            .expect("closed");
        serde_json::from_str(&line).unwrap()
    }

    async fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        let frame = format!("{}\n", json!({ "id": id, "method": method, "params": params }));
        self.write.write_all(frame.as_bytes()).await.unwrap();
        loop {
            let message = self.next().await;
            if message["id"] == id {
                return message;
            }
        }
    }
}

/// The JSON files of the profile, by name.
fn profile_files(folder: &Path) -> Value {
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".json") {
            files.insert(name, json!(std::fs::read_to_string(entry.path()).unwrap()));
        }
    }
    json!(files)
}

async fn run_case(case: &Value, locale: &str) {
    let name = case["name"].as_str().unwrap();
    let mock = server_mock::start(&case["routes"]);
    let origin = mock.origin.clone();
    let scratch = tempfile::tempdir().unwrap();
    let user_data = scratch.path().join("profile");
    let resources = scratch.path().join("resources").join("voice");
    std::fs::create_dir_all(&user_data).unwrap();
    std::fs::create_dir_all(&resources).unwrap();
    if case["runtime"] == true {
        std::fs::create_dir_all(resources.join("runtime")).unwrap();
        std::fs::write(resources.join("runtime").join(codebot_voice::host::sherpa::library_name()), b"").unwrap();
    }
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let sink = Arc::clone(&events);
    let downloads = origin.clone();
    let voice = Voice::new(VoiceConfig {
        user_data: user_data.clone(),
        resources,
        packaged: true,
        cipher: Arc::new(codebot_services::FakeCipher { persist: true }),
        services: codebot_app_services::AppServices::not_ready(),
        system_locale: Some(locale.to_owned()),
        host_command: Some(HostCommand { program: PathBuf::from("/no/voice/host"), arguments: Vec::new() }),
        groq_address: Some(format!("{origin}/openai/v1")),
        model_downloads: Some(Arc::new(move |url: &str| url.replace("https://huggingface.co", &downloads))),
        emit: Some(Arc::new(move |event: &str, payload: Value| sink.lock().unwrap().push(json!([event, payload])))),
        scribe: None,
        cloud_speech: Some(codebot_voice::cloud_speech::Endpoints {
            xai: format!("{origin}/tts"),
            elevenlabs: format!("{origin}/el/"),
        }),
        secrets: None,
        on_server: false,
    })
    .expect("voice");
    let mut registry = Registry::with_builtin();
    codebot_voice::register(&mut registry, &voice);
    let (client, server_side) = tokio::io::duplex(1 << 20);
    let (reader, writer) = tokio::io::split(server_side);
    let stop = CancellationToken::new();
    let server = tokio::spawn(serve(BufReader::new(reader), writer, registry, ServerConfig::default(), stop.clone()));
    let (reader, write) = tokio::io::split(client);
    let mut client = Client { lines: BufReader::new(reader).lines(), write };
    assert_eq!(client.next().await["event"], "$/ready");
    // The old model files of the start are removed in the background; let that settle before the first call.
    tokio::time::sleep(Duration::from_millis(50)).await;
    events.lock().unwrap().clear();
    let mut seen_requests = 0;
    for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
        let channel = step["channel"].as_str().unwrap();
        let reply = client.call(index as u64 + 1, channel, server_mock::fill(&step["wire"], &origin)).await;
        let answer = match reply.get("error") {
            Some(error) => json!({
                "error": error["message"],
                "reference": error["data"]["reference"].clone(),
            }),
            None => json!({ "result": reply["result"] }),
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        let emitted: Vec<Value> = std::mem::take(&mut *events.lock().unwrap());
        let requests: Vec<Value> = mock.requests.lock().unwrap()[seen_requests..].to_vec();
        seen_requests += requests.len();
        let mut actual = server_mock::placeholders(
            &json!({ "answer": answer, "events": emitted, "requests": requests }),
            &origin,
        );
        groq_address_as_in_electron(&mut actual["answer"]);
        for field in ["answer", "events", "requests"] {
            assert_eq!(actual[field], step[field], "{name}: step {index} {channel}: {field}");
        }
    }
    voice.stop().await;
    stop.cancel();
    drop(client);
    let _ = server.await;
    assert_eq!(server_mock::placeholders(&profile_files(&user_data), &origin), case["files"], "{name}: files");
}

/// The recorder sends the Groq calls to the mock with its `fetch`, while the Groq address of the service, and so the
/// error text `<host> answered with HTTP <status>.`, stays `api.groq.com`. The Rust service names the address that it
/// calls (the mock), so the text is read back with the real host, and its reference found again.
fn groq_address_as_in_electron(answer: &mut Value) {
    let Some(message) = answer["error"].as_str().filter(|message| message.starts_with("{host} answered with HTTP ")) else {
        return;
    };
    let error = codebot_voice::error::VoiceError::new(message.replace("{host}", "api.groq.com"));
    *answer = json!({ "error": error.message, "reference": error.reference });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn voice_channels_answer_like_electron_over_the_bridge() {
    let all = fixture();
    let locale = all["locale"].as_str().unwrap();
    let cases = all["cases"].as_array().unwrap();
    assert!(cases.len() >= 11);
    for case in cases {
        run_case(case, locale).await;
    }
}

fn plain_voice(user_data: &std::path::Path, on_server: bool) -> Arc<Voice> {
    Voice::new(VoiceConfig {
        user_data: user_data.to_path_buf(),
        resources: user_data.join("voice"),
        packaged: false,
        cipher: Arc::new(codebot_services::FakeCipher { persist: true }),
        services: codebot_app_services::AppServices::not_ready(),
        system_locale: Some("en-US".into()),
        host_command: None,
        groq_address: None,
        model_downloads: None,
        emit: None,
        scribe: None,
        cloud_speech: None,
        secrets: None,
        on_server,
    })
    .unwrap()
}

/// Every request of the group is registered, plus the two internal live voice methods.
#[test]
fn the_registry_has_every_voice_request() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _guard = runtime.enter();
    let scratch = tempfile::tempdir().unwrap();
    let voice = plain_voice(scratch.path(), false);
    let mut registry = Registry::new();
    codebot_voice::register(&mut registry, &voice);
    let methods = registry.methods();
    for method in codebot_voice::RENDERER_METHODS {
        assert!(methods.iter().any(|known| known == method), "{method}");
    }
    assert_eq!(methods.len(), codebot_voice::RENDERER_METHODS.len() + 2);
}

#[tokio::test]
async fn a_recording_for_a_ready_model_only_says_that_no_model_is_set_up() {
    for (on_server, place) in [(false, "Settings"), (true, "on this server")] {
        let scratch = tempfile::tempdir().unwrap();
        let runtime = scratch.path().join("voice").join("runtime");
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::write(runtime.join(codebot_voice::host::sherpa::library_name()), b"").unwrap();
        let voice = plain_voice(scratch.path(), on_server);
        let mut registry = Registry::new();
        codebot_voice::register(&mut registry, &voice);
        let mut wav = b"RIFF".to_vec();
        wav.extend(40u32.to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        wav.extend(16_000u32.to_le_bytes());
        wav.extend(32_000u32.to_le_bytes());
        wav.extend(b"\x02\0\x10\0data\x04\0\0\0\0\0\0\0");
        let audio = codebot_voice::bytes::encode(&wav);
        let (events, _received) = codebot_bridge::server::EventSink::channel(8);
        let answer = registry.call_in_process("voice:transcribe", json!({ "audio": audio, "onlyReadyModel": true }), events).await;
        let error = answer.expect_err("no model").message;
        assert!(error.starts_with("No speech recognition model") && error.contains(place), "{error}");
        assert_eq!(voice.dictation.get_model_status().await.unwrap().phase.name(), "missing");
    }
}
