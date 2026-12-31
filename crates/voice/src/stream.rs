//! Owned by VOICE-B: the ElevenLabs Scribe stream: `ScribeRealtimeSession` (`src/main/voice-cloud-stream.ts`) and the
//! stream part of `VoiceTranscriptionService` (`startStream`, `appendStream`, `finishStream`, `cancelStream`, the
//! `streamTranscript` event; `src/main/voice-transcription-service.ts`). Same socket messages, time limits, texts and
//! event order.
//!
//! The session keeps the TypeScript state machine. Its socket is a [`StreamSocket`] that [`OpenSocket`] makes (the TS
//! `OpenVoiceStreamSocket`): [`open_scribe_socket`] in the app (a WebSocket like `ws`, on the voice TLS settings), a
//! fake in tests.
use crate::contract;
use crate::error::{VoiceError, VoiceResult};
use crate::events::{self, Events};
use crate::inputs;
use crate::js;
use crate::prefs::{ApiKeyStore, VoicePreferenceStore};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

const SAMPLE_RATE: u32 = 16_000;
const OPEN_TIMEOUT: Duration = Duration::from_millis(15_000);
const FINAL_SEGMENT_TIMEOUT: Duration = Duration::from_millis(10_000);
const QUIET_FINISH: Duration = Duration::from_millis(1_500);
const IDLE_TIMEOUT: Duration = Duration::from_millis(15_000);
/// `VOICE_AUDIO_LIMITS.maximumSeconds * BYTES_PER_SECOND`.
const MAXIMUM_STREAM_BYTES: usize = contract::MAXIMUM_SECONDS as usize * 32_000;
const PROVIDER: &str = "ElevenLabs";
const HEARD_SAMPLE_LEVEL: u16 = 160;

/// The Scribe address. Tests point it at a local server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub scribe: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self { scribe: "wss://api.elevenlabs.io/v1/speech-to-text/realtime".to_owned() }
    }
}

/// `scribeRealtimeUrl(language)` on the address `base`.
pub fn scribe_realtime_url(base: &str, language: &str) -> String {
    let Ok(mut url) = url::Url::parse(base) else { return base.to_owned() };
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("model_id", "scribe_v2_realtime");
        query.append_pair("audio_format", "pcm_16000");
        query.append_pair("commit_strategy", "vad");
        if language != contract::AUTOMATIC_VOICE_LANGUAGE {
            query.append_pair("language_code", if language == "jw" { "jv" } else { language });
        }
    }
    url.to_string()
}

/// `VoiceStreamSocket`. Neither call may call back into the session.
pub trait StreamSocket: Send + Sync {
    fn send(&self, text: String);
    /// `terminate()`: drop the connection at once.
    fn close(&self);
}

/// `VoiceStreamSocketEvents`.
pub struct SocketEvents {
    pub on_message: Box<dyn Fn(String) + Send + Sync>,
    pub on_rejected: Box<dyn Fn(u16) + Send + Sync>,
    pub on_close: Box<dyn Fn() + Send + Sync>,
}

/// `OpenVoiceStreamSocket`: `(url, apiKey, events)`. It must not call `events` before it returns.
pub type OpenSocket = Arc<dyn Fn(&str, &str, SocketEvents) -> Box<dyn StreamSocket> + Send + Sync>;

struct ScribeSocket {
    outgoing: mpsc::UnboundedSender<String>,
    stop: CancellationToken,
}

impl StreamSocket for ScribeSocket {
    fn send(&self, text: String) {
        let _ = self.outgoing.send(text);
    }

    fn close(&self) {
        self.stop.cancel();
    }
}

impl Drop for ScribeSocket {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

enum Opened {
    Rejected(u16),
    Failed,
}

trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Io for T {}

async fn connect(url: &str, api_key: &str) -> Result<tokio_tungstenite::WebSocketStream<Box<dyn Io>>, Opened> {
    use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};
    let parsed = url::Url::parse(url).map_err(|_| Opened::Failed)?;
    let secure = match parsed.scheme() {
        "wss" => true,
        "ws" => false,
        _ => return Err(Opened::Failed),
    };
    let host = match parsed.host() {
        Some(url::Host::Domain(domain)) => domain.to_owned(),
        Some(url::Host::Ipv4(address)) => address.to_string(),
        Some(url::Host::Ipv6(address)) => address.to_string(),
        None => return Err(Opened::Failed),
    };
    let port = parsed.port().unwrap_or(if secure { 443 } else { 80 });
    let tcp = codebot_tls::tcp::connect(&host, port).await.map_err(|_| Opened::Failed)?;
    let _ = tcp.set_nodelay(true);
    let stream: Box<dyn Io> = if secure {
        let name = rustls::pki_types::ServerName::try_from(host).map_err(|_| Opened::Failed)?;
        let tls = tokio_rustls::TlsConnector::from(Arc::clone(&crate::http::TLS));
        Box::new(tls.connect(name, tcp).await.map_err(|_| Opened::Failed)?)
    } else {
        Box::new(tcp)
    };
    let mut request = url.into_client_request().map_err(|_| Opened::Failed)?;
    let key = tungstenite::http::HeaderValue::from_str(api_key).map_err(|_| Opened::Failed)?;
    request.headers_mut().insert("xi-api-key", key);
    match tokio_tungstenite::client_async(request, stream).await {
        Ok((socket, _)) => Ok(socket),
        Err(tungstenite::Error::Http(response)) => Err(Opened::Rejected(response.status().as_u16())),
        Err(_) => Err(Opened::Failed),
    }
}

/// `openScribeSocket`: a WebSocket with the `xi-api-key` header and a 15 s opening limit. A refused upgrade gives
/// `onRejected(status)`; a failed or ended connection gives `onClose`. `close` drops the connection without events.
pub fn open_scribe_socket(url: &str, api_key: &str, events: SocketEvents) -> Box<dyn StreamSocket> {
    use tokio_tungstenite::tungstenite::Message;
    let (outgoing, mut queued) = mpsc::unbounded_channel::<String>();
    let stop = CancellationToken::new();
    let (url, api_key, ended) = (url.to_owned(), api_key.to_owned(), stop.clone());
    tokio::spawn(async move {
        let opened = tokio::select! {
            () = ended.cancelled() => return,
            opened = tokio::time::timeout(OPEN_TIMEOUT, connect(&url, &api_key)) => opened,
        };
        let mut socket = match opened {
            Ok(Ok(socket)) => socket,
            Ok(Err(Opened::Rejected(status))) => return (events.on_rejected)(status),
            Ok(Err(Opened::Failed)) | Err(_) => return (events.on_close)(),
        };
        loop {
            tokio::select! {
                () = ended.cancelled() => return,
                text = queued.recv() => {
                    let Some(text) = text else { return };
                    if socket.send(Message::text(text)).await.is_err() {
                        return (events.on_close)();
                    }
                }
                message = socket.next() => match message {
                    Some(Ok(Message::Text(text))) => (events.on_message)(text.as_str().to_owned()),
                    Some(Ok(Message::Binary(data))) => (events.on_message)(String::from_utf8_lossy(&data).into_owned()),
                    Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return (events.on_close)(),
                },
            }
        }
    });
    Box::new(ScribeSocket { outgoing, stop })
}

/// `VoiceStreamFailure`: the text the renderer gets.
fn failure_for(category: &str) -> VoiceError {
    let provider = [("provider", PROVIDER)];
    match category {
        "auth_error" | "http-401" | "http-403" => VoiceError::text_with("error.voice.cloud.keyRejected", &provider),
        "quota_exceeded" => VoiceError::text_with("error.voice.cloud.quotaExceeded", &provider),
        "rate_limited" | "http-429" | "resource_exhausted" => {
            VoiceError::text_with("error.voice.cloud.rateLimited", &provider)
        }
        "unaccepted_terms" => VoiceError::text("error.voice.cloud.termsRequired"),
        _ => VoiceError::text("error.voice.transcriptionFailed"),
    }
}

fn stream_ended() -> VoiceError {
    VoiceError::text("error.voice.cloud.streamEnded")
}

static NO_SPACE_SCRIPT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}]").expect("regex")
});

/// A character of a script without spaces. `text.at(-1)` and `next[0]` are UTF-16 units in TypeScript: half of a
/// surrogate pair never matches, so a character outside the BMP never counts.
fn no_space(c: Option<char>) -> bool {
    c.is_some_and(|c| c.len_utf16() == 1 && NO_SPACE_SCRIPT.is_match(c.encode_utf8(&mut [0; 4])))
}

/// `joinSegments(segments)`.
fn join_segments<'a>(segments: impl IntoIterator<Item = &'a str>) -> String {
    let mut text = String::new();
    for segment in segments {
        let next = js::trim(segment);
        if next.is_empty() {
            continue;
        }
        let joint = !text.is_empty() && !(no_space(text.chars().next_back()) && no_space(next.chars().next()));
        if joint {
            text.push(' ');
        }
        text.push_str(next);
    }
    text
}

fn has_sound(pcm: &[u8]) -> bool {
    pcm.chunks_exact(2).any(|sample| i16::from_le_bytes([sample[0], sample[1]]).unsigned_abs() >= HEARD_SAMPLE_LEVEL)
}

#[derive(Clone)]
enum Phase {
    Opening,
    Streaming,
    Finishing,
    Ended,
    Failed(VoiceError),
}

#[derive(Clone, Copy)]
enum Timer {
    Open = 0,
    Finish = 1,
    Idle = 2,
}

type ReadySender = oneshot::Sender<Result<(), VoiceError>>;
type FinishSender = oneshot::Sender<Option<VoiceError>>;

/// The state of `ScribeRealtimeSession` (TypeScript runs it on one thread; here it is behind one lock).
struct Core {
    this: Weak<Mutex<Core>>,
    phase: Phase,
    committed: Vec<String>,
    partial: String,
    unanswered_sound: bool,
    settle_ready: Option<ReadySender>,
    settle_finish: Option<FinishSender>,
    timers: [Option<(u64, tokio::task::AbortHandle)>; 3],
    next_timer: u64,
    socket: Option<Box<dyn StreamSocket>>,
    on_text: Arc<dyn Fn(String) + Send + Sync>,
}

fn lock(core: &Mutex<Core>) -> MutexGuard<'_, Core> {
    core.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Core {
    fn text(&self) -> String {
        join_segments(self.committed.iter().map(String::as_str).chain([self.partial.as_str()]))
    }

    fn close_socket(&self) {
        if let Some(socket) = &self.socket {
            socket.close();
        }
    }

    fn send_chunk(&self, audio: &str, commit: bool) {
        if let Some(socket) = &self.socket {
            let message = json!({
                "message_type": "input_audio_chunk",
                "audio_base_64": audio,
                "commit": commit,
                "sample_rate": SAMPLE_RATE,
            });
            socket.send(message.to_string());
        }
    }

    fn arm(&mut self, timer: Timer, delay: Duration, fire: fn(&mut Core)) {
        self.clear(timer);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        self.next_timer += 1;
        let id = self.next_timer;
        let core = self.this.clone();
        // The deadline counts from now (`setTimeout`), not from the first poll of the task.
        let deadline = tokio::time::Instant::now() + delay;
        let task = runtime.spawn(async move {
            tokio::time::sleep_until(deadline).await;
            let Some(core) = core.upgrade() else { return };
            let mut core = lock(&core);
            if core.timers[timer as usize].as_ref().is_some_and(|(armed, _)| *armed == id) {
                core.timers[timer as usize] = None;
                fire(&mut core);
            }
        });
        self.timers[timer as usize] = Some((id, task.abort_handle()));
    }

    fn clear(&mut self, timer: Timer) {
        if let Some((_, task)) = self.timers[timer as usize].take() {
            task.abort();
        }
    }

    fn clear_timers(&mut self) {
        for timer in [Timer::Open, Timer::Finish, Timer::Idle] {
            self.clear(timer);
        }
    }

    fn arm_idle_timer(&mut self) {
        self.arm(Timer::Idle, IDLE_TIMEOUT, |core| core.fail("idle"));
    }

    fn arm_finish_timer(&mut self) {
        let complete = self.partial.is_empty() && !self.unanswered_sound;
        let delay = if complete { QUIET_FINISH } else { FINAL_SEGMENT_TIMEOUT };
        self.arm(Timer::Finish, delay, |core| core.end_finish(None));
    }

    fn append(&mut self, pcm: &[u8]) -> VoiceResult<()> {
        match &self.phase {
            Phase::Failed(failure) => return Err(failure.clone()),
            Phase::Streaming => {}
            _ => return Err(stream_ended()),
        }
        self.arm_idle_timer();
        if !pcm.is_empty() {
            self.unanswered_sound |= has_sound(pcm);
            self.send_chunk(&STANDARD.encode(pcm), false);
        }
        Ok(())
    }

    fn begin_finish(&mut self) -> VoiceResult<oneshot::Receiver<Option<VoiceError>>> {
        match &self.phase {
            Phase::Failed(failure) => return Err(failure.clone()),
            Phase::Streaming => {}
            _ => return Err(stream_ended()),
        }
        self.phase = Phase::Finishing;
        self.clear(Timer::Idle);
        let (settle, done) = oneshot::channel();
        self.settle_finish = Some(settle);
        self.send_chunk("", true);
        self.arm_finish_timer();
        Ok(done)
    }

    fn cancel(&mut self) {
        if matches!(self.phase, Phase::Ended | Phase::Failed(_)) {
            return;
        }
        if matches!(self.phase, Phase::Finishing) {
            self.end_finish(Some(stream_ended()));
            return;
        }
        self.phase = Phase::Ended;
        self.clear_timers();
        if let Some(settle) = self.settle_ready.take() {
            let _ = settle.send(Err(stream_ended()));
        }
        self.close_socket();
    }

    fn receive(&mut self, raw: &str) {
        let Ok(Value::Object(message)) = serde_json::from_str::<Value>(raw) else {
            return self.fail("invalid-message");
        };
        let Some(Value::String(kind)) = message.get("message_type") else {
            return self.fail("invalid-message");
        };
        let text = message.get("text").and_then(Value::as_str);
        let finishing = matches!(self.phase, Phase::Finishing);
        match (kind.as_str(), text) {
            ("session_started", _) => {
                if !matches!(self.phase, Phase::Opening) {
                    return;
                }
                self.phase = Phase::Streaming;
                self.clear(Timer::Open);
                self.arm_idle_timer();
                if let Some(settle) = self.settle_ready.take() {
                    let _ = settle.send(Ok(()));
                }
            }
            ("partial_transcript", Some(text)) => {
                self.partial = text.to_owned();
                self.unanswered_sound = false;
                self.text_changed();
                if finishing {
                    self.arm_finish_timer();
                }
            }
            ("committed_transcript", Some(text)) => {
                self.committed.push(text.to_owned());
                self.partial.clear();
                self.unanswered_sound = false;
                self.text_changed();
                if finishing {
                    self.end_finish(None);
                }
            }
            (kind, _) if kind == "warning" || kind.starts_with("committed_transcript_") || kind == "edited_transcript" => {}
            ("commit_throttled" | "insufficient_audio_activity", _) if finishing => self.end_finish(None),
            (kind, _) => {
                let kind = kind.to_owned();
                self.fail(&kind);
            }
        }
    }

    fn text_changed(&self) {
        if matches!(self.phase, Phase::Streaming | Phase::Finishing) {
            (self.on_text)(self.text());
        }
    }

    fn end_finish(&mut self, failure: Option<VoiceError>) {
        let Some(settle) = self.settle_finish.take() else { return };
        self.clear_timers();
        self.phase = match &failure {
            Some(failure) => Phase::Failed(failure.clone()),
            None => Phase::Ended,
        };
        if failure.is_none() && !self.partial.is_empty() {
            let partial = std::mem::take(&mut self.partial);
            self.committed.push(partial);
        }
        let _ = settle.send(failure);
    }

    fn fail(&mut self, category: &str) {
        if matches!(self.phase, Phase::Ended | Phase::Failed(_)) {
            return;
        }
        tracing::warn!(category, "ElevenLabs ended a dictation stream.");
        let failure = failure_for(category);
        if matches!(self.phase, Phase::Finishing) {
            self.end_finish(Some(failure));
            return;
        }
        self.phase = Phase::Failed(failure.clone());
        self.clear_timers();
        if let Some(settle) = self.settle_ready.take() {
            let _ = settle.send(Err(failure));
        }
        self.close_socket();
    }

    fn closed(&mut self) {
        if matches!(self.phase, Phase::Finishing) && !self.unanswered_sound {
            self.end_finish(None);
        } else {
            self.fail("closed");
        }
    }
}

/// `ScribeRealtimeSession`.
pub struct ScribeSession {
    core: Arc<Mutex<Core>>,
}

impl ScribeSession {
    /// `new ScribeRealtimeSession({ url, apiKey, open, onText })`, and its `ready` promise.
    pub fn open(
        url: &str,
        api_key: &str,
        open: &OpenSocket,
        on_text: Arc<dyn Fn(String) + Send + Sync>,
    ) -> (Arc<Self>, oneshot::Receiver<Result<(), VoiceError>>) {
        let (settle_ready, ready) = oneshot::channel();
        let core = Arc::new_cyclic(|this| {
            Mutex::new(Core {
                this: this.clone(),
                phase: Phase::Opening,
                committed: Vec::new(),
                partial: String::new(),
                unanswered_sound: false,
                settle_ready: Some(settle_ready),
                settle_finish: None,
                timers: [None, None, None],
                next_timer: 0,
                socket: None,
                on_text,
            })
        });
        let (message, rejected, closed) = (Arc::downgrade(&core), Arc::downgrade(&core), Arc::downgrade(&core));
        let socket = open(
            url,
            api_key,
            SocketEvents {
                on_message: Box::new(move |text| {
                    if let Some(core) = message.upgrade() {
                        lock(&core).receive(&text);
                    }
                }),
                on_rejected: Box::new(move |status| {
                    if let Some(core) = rejected.upgrade() {
                        lock(&core).fail(&format!("http-{status}"));
                    }
                }),
                on_close: Box::new(move || {
                    if let Some(core) = closed.upgrade() {
                        lock(&core).closed();
                    }
                }),
            },
        );
        {
            let mut state = lock(&core);
            state.socket = Some(socket);
            state.arm(Timer::Open, OPEN_TIMEOUT, |core| core.fail("open-timeout"));
        }
        (Arc::new(Self { core }), ready)
    }

    /// `text`: the committed segments and the partial one, joined.
    pub fn text(&self) -> String {
        lock(&self.core).text()
    }

    /// `append(pcm)`.
    pub fn append(&self, pcm: &[u8]) -> VoiceResult<()> {
        lock(&self.core).append(pcm)
    }

    /// `finish()`: the final text.
    pub async fn finish(&self) -> VoiceResult<String> {
        let done = lock(&self.core).begin_finish()?;
        let failure = done.await.unwrap_or_else(|_| Some(stream_ended()));
        let core = lock(&self.core);
        core.close_socket();
        match failure {
            Some(failure) => Err(failure),
            None => Ok(core.text()),
        }
    }

    /// `cancel()`.
    pub fn cancel(&self) {
        lock(&self.core).cancel();
    }
}

struct ActiveStream {
    id: String,
    session: Arc<ScribeSession>,
    bytes: usize,
}

type Current = Arc<Mutex<Option<ActiveStream>>>;

fn current(stream: &Current) -> MutexGuard<'_, Option<ActiveStream>> {
    stream.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `#endStream(streamId?)`: forget the stream (only that one, when `id` is given) and cancel its session.
fn end_stream(stream: &Current, id: Option<&str>) {
    let ended = {
        let mut active = current(stream);
        match active.as_ref() {
            Some(found) if id.is_none_or(|id| found.id == id) => active.take(),
            _ => None,
        }
    };
    if let Some(ended) = ended {
        ended.session.cancel();
    }
}

/// Ends the stream when the call is dropped before it settles (`Effect.onInterrupt`, `Effect.ensuring`).
struct EndOnDrop {
    stream: Current,
    id: String,
    armed: bool,
}

impl Drop for EndOnDrop {
    fn drop(&mut self) {
        if self.armed {
            end_stream(&self.stream, Some(&self.id));
        }
    }
}

/// The stream part of `VoiceTranscriptionService`: one stream at a time.
pub struct StreamService {
    keys: Arc<ApiKeyStore>,
    prefs: Arc<VoicePreferenceStore>,
    events: Events,
    endpoints: Endpoints,
    open: OpenSocket,
    stream: Current,
}

impl StreamService {
    /// `keys`: the ElevenLabs key (`voice-api-key.json`); `prefs`: the dictation settings.
    pub fn new(keys: Arc<ApiKeyStore>, prefs: Arc<VoicePreferenceStore>, events: Events, endpoints: Endpoints) -> Self {
        Self { keys, prefs, events, endpoints, open: Arc::new(open_scribe_socket), stream: Arc::default() }
    }

    /// Another socket maker (tests).
    pub fn with_opener(mut self, open: OpenSocket) -> Self {
        self.open = open;
        self
    }

    /// `voice:start-stream`: `startStream()`, `{ streamId }` once Scribe has started the session.
    pub async fn start(&self) -> VoiceResult<Value> {
        self.end();
        let (settings, _) = self.prefs.get();
        let key = self.keys.get().filter(|key| !key.is_empty());
        let Some(key) = key.filter(|_| settings.model_id == contract::ELEVENLABS_VOICE_MODEL_ID) else {
            return Err(VoiceError::text_with("error.voice.cloud.keyRequired", &[("provider", PROVIDER)]));
        };
        let id = uuid::Uuid::new_v4().to_string();
        let on_text: Arc<dyn Fn(String) + Send + Sync> = {
            let (stream, events, id) = (Arc::downgrade(&self.stream), self.events.clone(), id.clone());
            Arc::new(move |text: String| {
                let Some(stream) = stream.upgrade() else { return };
                if current(&stream).as_ref().is_some_and(|active| active.id == id) {
                    events.emit(events::STREAM_TRANSCRIPT, json!({ "streamId": id, "text": text }));
                }
            })
        };
        let url = scribe_realtime_url(&self.endpoints.scribe, &settings.language);
        let (session, ready) = ScribeSession::open(&url, &key, &self.open, on_text);
        *current(&self.stream) = Some(ActiveStream { id: id.clone(), session, bytes: 0 });
        let mut guard = EndOnDrop { stream: Arc::clone(&self.stream), id: id.clone(), armed: true };
        let started = ready.await.unwrap_or_else(|_| Err(stream_ended()));
        match started {
            Ok(()) => {
                guard.armed = false;
                Ok(json!({ "streamId": id }))
            }
            Err(failure) => Err(VoiceError::new(failure.message)),
        }
    }

    /// `voice:append-stream`: `appendStream(parseVoiceStreamAudio(input))`.
    pub async fn append(&self, input: &Value) -> VoiceResult<Value> {
        let (id, pcm) = inputs::voice_stream_audio(input)?;
        let session = {
            let mut active = current(&self.stream);
            let Some(stream) = active.as_mut().filter(|stream| stream.id == id) else { return Err(stream_ended()) };
            stream.bytes += pcm.len();
            if stream.bytes > MAXIMUM_STREAM_BYTES {
                drop(active);
                end_stream(&self.stream, Some(&id));
                return Err(VoiceError::text("error.voice.cloud.tooLong"));
            }
            Arc::clone(&stream.session)
        };
        session.append(&pcm).map_err(|failure| VoiceError::new(failure.message))?;
        Ok(Value::Null)
    }

    /// `voice:finish-stream`: `finishStream(parseVoiceStream(input))`, `{ text }`.
    pub async fn finish(&self, input: &Value) -> VoiceResult<Value> {
        let id = inputs::voice_stream(input)?;
        let session = self.active(&id)?;
        let guard = EndOnDrop { stream: Arc::clone(&self.stream), id, armed: true };
        let text = session.finish().await;
        drop(guard);
        let text = text.map_err(|failure| VoiceError::new(failure.message))?;
        if js::length(&text) > contract::MESSAGE_TEXT_LIMIT {
            return Err(VoiceError::new("The voice transcript is too long."));
        }
        Ok(json!({ "text": text }))
    }

    /// `voice:cancel-stream`: `cancelStream(parseVoiceStream(input))`.
    pub fn cancel(&self, input: &Value) -> VoiceResult<Value> {
        let id = inputs::voice_stream(input)?;
        end_stream(&self.stream, Some(&id));
        Ok(Value::Null)
    }

    /// `#endStream()`: the ElevenLabs key was removed, or the app stops.
    pub fn end(&self) {
        end_stream(&self.stream, None);
    }

    fn active(&self, id: &str) -> VoiceResult<Arc<ScribeSession>> {
        match current(&self.stream).as_ref() {
            Some(stream) if stream.id == id => Ok(Arc::clone(&stream.session)),
            _ => Err(stream_ended()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_join_like_typescript() {
        assert_eq!(join_segments(["a ", " b", "", "  "]), "a b");
        assert_eq!(join_segments(["日本", "語"]), "日本語");
        assert_eq!(join_segments(["日本", "word"]), "日本 word");
        assert_eq!(join_segments(["\u{20000}", "語"]), "\u{20000} 語");
        assert_eq!(join_segments(["สวัสดี", "ครับ"]), "สวัสดีครับ");
    }

    #[test]
    fn the_url_carries_the_model_and_language() {
        let base = Endpoints::default().scribe;
        assert_eq!(
            scribe_realtime_url(&base, "automatic"),
            "wss://api.elevenlabs.io/v1/speech-to-text/realtime?model_id=scribe_v2_realtime&audio_format=pcm_16000&commit_strategy=vad"
        );
        assert!(scribe_realtime_url(&base, "jw").ends_with("&language_code=jv"));
        assert!(scribe_realtime_url(&base, "de").ends_with("&language_code=de"));
    }

    #[test]
    fn failures_have_the_typescript_texts() {
        assert_eq!(failure_for("http-401").message, failure_for("auth_error").message);
        assert_eq!(failure_for("idle").message, VoiceError::text("error.voice.transcriptionFailed").message);
    }
}
