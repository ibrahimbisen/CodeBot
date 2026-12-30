//! Owned by VOICE-B: the voice server (`src/main/voice-server-service.ts`): an OpenAI-compatible server that the user
//! adds for dictation (`audio/transcriptions`) and speech (`audio/speech`). Same requests, timeouts, size limits,
//! texts and fields of the failures, and the same preference file (`voice-server.json`) and sealed key file
//! (`voice-server-key.json`) through [`crate::prefs`].
//!
//! [`transcribe_recording`] is also the Groq dictation of the transcription service (`transcribeRecording`).
use crate::bytes;
use crate::contract::{self, VoiceServerRoutes};
use crate::error::{VoiceError, VoiceResult};
use crate::events::{self, Events};
use crate::http;
use crate::inputs::{self, ServerConnection};
use crate::joined;
use crate::prefs::{ApiKeyStore, KeySaveFailure, VoiceServerPreferenceStore};
use crate::text;
use codebot_app_services::AppServices;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PROBE_TIMEOUT: Duration = Duration::from_millis(8_000);
const TRANSCRIPTION_TIMEOUT_MS: f64 = 120_000.0;
const TRANSCRIPTION_TIMEOUT_PER_AUDIO_SECOND_MS: f64 = 1_000.0;
const WAV_BYTES_PER_SECOND: f64 = 32_000.0;
const SPEECH_TIMEOUT: Duration = Duration::from_millis(120_000);
const LIST_BODY_LIMIT: usize = 1024 * 1024;
const SPEECH_BODY_LIMIT: usize = 32 * 1024 * 1024;

/// `registerSecretValue` of `@codebot/logging`: the app's log redaction learns a key that the user typed.
pub type SecretSink = Arc<dyn Fn(&str) + Send + Sync>;

/// `StatusText`: the caller's own text for a refused HTTP status, or `None` for the general texts.
pub type StatusText<'a> = &'a (dyn Fn(u16) -> Option<String> + Send + Sync);

/// `ServerTarget`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerTarget {
    pub address: String,
    pub api_key: Option<String>,
}

/// `TranscriptionCaller`: the name in the log line and the caller's texts for refused statuses.
#[derive(Clone, Copy)]
pub struct TranscriptionCaller<'a> {
    pub label: &'a str,
    pub refused: Option<StatusText<'a>>,
}

/// `VoiceServerFailure`: the field that the settings show the message at (`address` or `apiKey`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerFailure {
    pub field: &'static str,
    pub message: String,
}

impl ServerFailure {
    fn address(message: String) -> Self {
        Self { field: "address", message }
    }
}

/// `new VoiceOperationError({ cause: new Error(failure.message) })`.
impl From<ServerFailure> for VoiceError {
    fn from(failure: ServerFailure) -> Self {
        VoiceError::new(failure.message)
    }
}

fn host_text(key: &str, host: &str) -> String {
    text::text_with(key, &[("host", host)])
}

/// The body of a request (`RequestInit.body`, with the content type that comes with it).
enum Body {
    None,
    Json(String),
    Form(String, Vec<u8>),
}

/// `exchange(fetcher, target, path, init, timeoutMs, read, refused)`: the time limit covers the answer's body too.
async fn exchange<T>(
    target: &ServerTarget,
    path: &str,
    body: Body,
    timeout: Duration,
    refused: Option<StatusText<'_>>,
    read: impl AsyncFnOnce(reqwest::Response, &str) -> Result<T, ServerFailure>,
) -> Result<T, ServerFailure> {
    let host = contract::voice_server_host(&target.address);
    let work = async {
        let mut url = url::Url::parse(&target.address)
            .map_err(|_| ServerFailure::address(text::text("error.provider.baseUrlInvalid")))?;
        let joined = format!("{}/{path}", url.path().trim_end_matches('/'));
        url.set_path(&joined);
        let unreachable = || ServerFailure::address(host_text("error.provider.discoveryUnreachable", &host));
        // `fetch` refuses a URL with credentials (a TypeError) and fails for every scheme but http and https.
        if !url.username().is_empty() || url.password().is_some() || !matches!(url.scheme(), "http" | "https") {
            return Err(unreachable());
        }
        let request = match body {
            Body::None => http::CALLS.get(url),
            Body::Json(text) => {
                http::CALLS.post(url).header(reqwest::header::CONTENT_TYPE, "application/json").body(text)
            }
            Body::Form(content_type, data) => {
                http::CALLS.post(url).header(reqwest::header::CONTENT_TYPE, content_type).body(data)
            }
        };
        let mut request = request.header(reqwest::header::ACCEPT, "*/*");
        if let Some(key) = target.api_key.as_deref().filter(|key| !key.is_empty()) {
            request = request.header(reqwest::header::AUTHORIZATION, format!("Bearer {key}"));
        }
        let response = request.send().await.map_err(|_| unreachable())?;
        let status = response.status().as_u16();
        let ok = response.status().is_success();
        if !ok && let Some(explained) = refused.and_then(|refused| refused(status)) {
            return Err(ServerFailure::address(explained));
        }
        if (300..400).contains(&status) {
            return Err(ServerFailure::address(host_text("error.provider.discoveryRedirect", &host)));
        }
        if status == 401 || status == 403 {
            return Err(ServerFailure { field: "apiKey", message: host_text("error.voice.server.keyRefused", &host) });
        }
        if !ok {
            let status = status.to_string();
            return Err(ServerFailure::address(text::text_with(
                "error.provider.discoveryHttp",
                &[("host", &host), ("status", &status)],
            )));
        }
        read(response, &host).await
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(result) => result,
        Err(_) => Err(ServerFailure::address(host_text("error.provider.discoveryTimeout", &host))),
    }
}

/// `readBody(response, host, limit)`.
async fn read_body(response: reqwest::Response, host: &str, limit: usize) -> Result<Vec<u8>, ServerFailure> {
    http::read_limited(response, limit).await.map_err(|failure| match failure {
        http::BodyFailure::TooLarge => ServerFailure::address(host_text("error.voice.server.tooLarge", host)),
        http::BodyFailure::Unreadable => {
            ServerFailure::address(host_text("error.provider.discoveryUnreachable", host))
        }
    })
}

/// `readJson(response, host, limit)`: `JSON.parse(body.toString("utf8"))`.
async fn read_json(response: reqwest::Response, host: &str, limit: usize) -> Result<Value, ServerFailure> {
    let body = read_body(response, host, limit).await?;
    serde_json::from_str(&String::from_utf8_lossy(&body))
        .map_err(|_| ServerFailure::address(host_text("error.voice.server.invalidAnswer", host)))
}

fn transcription_timeout(wav_bytes: usize) -> Duration {
    let timeout_ms = TRANSCRIPTION_TIMEOUT_MS
        .max(wav_bytes as f64 / WAV_BYTES_PER_SECOND * TRANSCRIPTION_TIMEOUT_PER_AUDIO_SECOND_MS);
    Duration::from_secs_f64(timeout_ms / 1000.0)
}

/// `transcribeRecording(fetcher, target, model, wav, language, caller)`: `{ text }` (trimmed).
pub async fn transcribe_recording(
    target: &ServerTarget,
    model: &str,
    wav: &[u8],
    language: &str,
    caller: &TranscriptionCaller<'_>,
) -> VoiceResult<Value> {
    let mut form = http::Multipart::new()
        .file("file", "audio.wav", "audio/wav", wav)
        .text("model", model)
        .text("response_format", "json");
    if language != contract::AUTOMATIC_VOICE_LANGUAGE {
        form = form.text("language", language);
    }
    let (content_type, body) = form.finish();
    let started = Instant::now();
    let answer = exchange(
        target,
        "audio/transcriptions",
        Body::Form(content_type, body),
        transcription_timeout(wav.len()),
        caller.refused,
        async |response, host| read_json(response, host, LIST_BODY_LIMIT).await,
    )
    .await
    .and_then(|body| match body.get("text") {
        Some(Value::String(text)) => Ok(json!({ "text": crate::js::trim(text) })),
        _ => Err(ServerFailure::address(host_text(
            "error.voice.server.invalidAnswer",
            &contract::voice_server_host(&target.address),
        ))),
    });
    answer.map_err(|failure| {
        tracing::warn!("{} transcription failed after {}ms.", caller.label, started.elapsed().as_millis());
        VoiceError::from(failure)
    })
}

/// `listModels(fetcher, target)`: `{ transcription, speech, voices }`.
async fn list_models(target: &ServerTarget) -> Result<Value, ServerFailure> {
    let body = exchange(target, "models", Body::None, PROBE_TIMEOUT, None, async |response, host| {
        read_json(response, host, LIST_BODY_LIMIT).await
    })
    .await?;
    let Some((transcription, speech)) = contract::voice_server_model_lists(&body) else {
        return Err(ServerFailure::address(host_text(
            "error.provider.discoveryInvalid",
            &contract::voice_server_host(&target.address),
        )));
    };
    let voices = if speech.is_empty() { Vec::new() } else { list_voices(target).await };
    Ok(json!({ "transcription": transcription, "speech": speech, "voices": voices }))
}

/// `listVoices(fetcher, target)`: the names of the first path that gives some, else the OpenAI voices.
async fn list_voices(target: &ServerTarget) -> Vec<String> {
    for path in contract::VOICE_SERVER_VOICE_PATHS {
        let voices = exchange(target, path, Body::None, PROBE_TIMEOUT, None, async |response, host| {
            read_json(response, host, LIST_BODY_LIMIT).await
        })
        .await
        .map(|body| contract::voice_server_voice_names(&body))
        .unwrap_or_default();
        if !voices.is_empty() {
            return voices;
        }
    }
    contract::OPENAI_VOICES.iter().map(|voice| (*voice).to_owned()).collect()
}

fn route_off() -> VoiceError {
    VoiceError::text("error.voice.server.routeOff")
}

/// `VoiceServerService`.
pub struct VoiceServerService {
    preferences: Arc<VoiceServerPreferenceStore>,
    key: Arc<ApiKeyStore>,
    events: Events,
    secrets: Option<SecretSink>,
    services: AppServices,
    /// One `set` at a time, so that the key and the preference file change together.
    writes: tokio::sync::Mutex<()>,
}

impl VoiceServerService {
    /// `preferences`: `voice-server.json`; `key`: the sealed `voice-server-key.json`. The caller loads both.
    pub fn new(preferences: Arc<VoiceServerPreferenceStore>, key: Arc<ApiKeyStore>, events: Events) -> Self {
        let services = AppServices::not_ready();
        Self { preferences, key, events, secrets: None, services, writes: tokio::sync::Mutex::new(()) }
    }

    /// The app's log redaction (`registerSecretValue`), for a key that the user types in.
    pub fn with_secret_sink(mut self, secrets: SecretSink) -> Self {
        self.secrets = Some(secrets);
        self
    }

    pub fn with_services(mut self, services: AppServices) -> Self {
        self.services = services;
        self
    }

    /// `get(): VoiceServerSettings | null` (`voice:get-server`).
    pub fn get(&self) -> Value {
        match self.preferences.get() {
            None => Value::Null,
            Some(server) => {
                let mut settings = json!({
                    "address": server.address,
                    "hasApiKey": self.key.get().is_some(),
                    "routes": server.routes_json,
                });
                if let Some(server_id) = &server.server_id {
                    settings["serverId"] = json!(server_id);
                }
                settings
            }
        }
    }

    pub fn shared_routes(&self) -> VoiceServerRoutes {
        let off = VoiceServerRoutes {
            dictation: false,
            speech: false,
            transcription_model: None,
            speech_model: None,
            voice: None,
        };
        let Some(server) = self.preferences.get().filter(|server| server.server_id.is_none()) else { return off };
        let VoiceServerRoutes { dictation, speech, transcription_model, speech_model, voice } = server.routes;
        VoiceServerRoutes {
            dictation,
            speech,
            transcription_model: transcription_model.filter(|_| dictation),
            speech_model: speech_model.filter(|_| speech),
            voice: voice.filter(|_| speech),
        }
    }

    /// `dictates()`: the server takes the dictation.
    pub fn dictates(&self) -> bool {
        self.preferences.get().is_some_and(|server| server.routes.dictation)
    }

    /// `speaks()`: the server reads the replies aloud.
    pub fn speaks(&self) -> bool {
        self.preferences.get().is_some_and(|server| server.routes.speech)
    }

    /// `voice:probe-server`: `probe(parseVoiceServerConnection(input))`, a `VoiceServerProbe`.
    pub async fn probe(&self, input: &Value) -> VoiceResult<Value> {
        let connection = inputs::voice_server_connection(input)?;
        if let Some(server_id) = &connection.server_id {
            return Ok(match joined::models(&self.services, server_id).await {
                Ok(models) => json!({ "ok": true, "models": models }),
                Err(failure) => json!({ "ok": false, "field": "address", "message": failure.message }),
            });
        }
        let target = ServerTarget { api_key: self.key_for(&connection), address: connection.address };
        Ok(match list_models(&target).await {
            Ok(models) => json!({ "ok": true, "models": models }),
            Err(failure) => json!({ "ok": false, "field": failure.field, "message": failure.message }),
        })
    }

    /// `voice:set-server`: `set(parseVoiceServerSave(input).server)`, the new `VoiceServerSettings | null`. It queues
    /// `voice:server-settings` with them before it answers.
    pub async fn set(&self, input: &Value) -> VoiceResult<Value> {
        let save = inputs::voice_server_save(input)?;
        self.save(save).await
    }

    async fn save(&self, save: Option<(ServerConnection, VoiceServerRoutes)>) -> VoiceResult<Value> {
        let _write = self.writes.lock().await;
        let api_key = save.as_ref().and_then(|(connection, _)| self.key_for(connection));
        let previous_key = self.key.get();
        // The failure's cause reaches the renderer as it is (`VoiceOperationError({ cause })`).
        self.key.set(api_key).await.map_err(|failure| match failure {
            KeySaveFailure::File(error) | KeySaveFailure::Cipher(error) => error,
        })?;
        let saved = match save {
            Some((ServerConnection { server_id: Some(server_id), .. }, routes)) => {
                self.preferences.set_joined(server_id, routes).await
            }
            save => self.preferences.set(save.map(|(connection, routes)| (connection.address, routes))).await,
        };
        if let Err(error) = saved {
            if self.key.set(previous_key).await.is_err() {
                let _ = self.key.set(None).await;
            }
            return Err(error);
        }
        let settings = self.get();
        self.events.emit(events::SERVER_SETTINGS, settings.clone());
        Ok(settings)
    }

    /// `transcribe(wav, language)`: `{ text }` from the server's transcription model.
    pub async fn transcribe(&self, wav: Vec<u8>, language: &str) -> VoiceResult<Value> {
        let Some(server) = self.preferences.get() else { return Err(route_off()) };
        let model = match (&server.routes.transcription_model, server.routes.dictation) {
            (Some(model), true) => model.clone(),
            _ => return Err(route_off()),
        };
        if let Some(server_id) = &server.server_id {
            let timeout = transcription_timeout(wav.len());
            return joined::transcribe(&self.services, server_id, wav, language, timeout).await;
        }
        let host = contract::voice_server_host(&server.address);
        let short = contract::short_voice_server_model(&model);
        let refused = move |status: u16| {
            (status == 404).then(|| {
                text::text_with("error.voice.server.modelUnsupported", &[("host", &host), ("model", &short)])
            })
        };
        let target = ServerTarget { address: server.address.clone(), api_key: self.key.get() };
        let caller = TranscriptionCaller { label: "Voice server", refused: Some(&refused) };
        transcribe_recording(&target, &model, &wav, language, &caller).await
    }

    /// `speak(text)`: `{ pcm, sampleRate }` (mono 16-bit PCM) from the server's speech model.
    pub async fn speak(&self, text: &str) -> VoiceResult<Value> {
        let (pcm, sample_rate) = self.speak_pcm(text).await?;
        Ok(json!({ "pcm": bytes::encode(&pcm), "sampleRate": sample_rate }))
    }

    pub async fn speak_pcm(&self, text: &str) -> VoiceResult<(Vec<u8>, u32)> {
        let Some(server) = self.preferences.get() else { return Err(route_off()) };
        let routes = &server.routes;
        let (Some(model), Some(voice), true) = (&routes.speech_model, &routes.voice, routes.speech) else {
            return Err(route_off());
        };
        if let Some(server_id) = &server.server_id {
            return joined::speak(&self.services, server_id, text, SPEECH_TIMEOUT).await;
        }
        let body = json!({ "model": model, "input": text, "voice": voice, "response_format": "wav" }).to_string();
        let target = ServerTarget { address: server.address.clone(), api_key: self.key.get() };
        let spoken =
            exchange(&target, "audio/speech", Body::Json(body), SPEECH_TIMEOUT, None, async |response, host| {
                let wav = read_body(response, host, SPEECH_BODY_LIMIT).await?;
                contract::decode_voice_server_wav(&wav)
                    .ok_or_else(|| ServerFailure::address(host_text("error.voice.server.invalidAudio", host)))
            })
            .await?;
        Ok(spoken)
    }

    /// `#keyFor(connection)`: the typed key, else the saved key when the address has the saved server's origin.
    fn key_for(&self, connection: &ServerConnection) -> Option<String> {
        if let Some(key) = connection.api_key.as_ref().filter(|key| !key.is_empty()) {
            if let Some(secrets) = &self.secrets {
                secrets(key);
            }
            return Some(key.clone());
        }
        let saved = self.preferences.get()?;
        let same = match (contract::http_origin(&saved.address), contract::http_origin(&connection.address)) {
            (Some(saved), Some(typed)) => saved == typed,
            _ => false,
        };
        if same { self.key.get() } else { None }
    }
}
