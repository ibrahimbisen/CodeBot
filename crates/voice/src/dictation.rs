//! `VoiceTranscriptionService` (src/main/voice-transcription-service.ts) without the stream, which is in
//! [`crate::stream`]: the dictation models, their statuses, the API keys of the dictation providers, and the
//! transcription of a recording on this computer or at Groq.
use crate::contract::{self, VoiceSettings};
use crate::error::{VoiceError, VoiceResult};
use crate::events::{self, Events};
use crate::host::Failure;
use crate::host::transcription::Engine;
use crate::hostproc::{AskError, HostClient};
use crate::models::{ModelService, ModelStatus, Phase};
use crate::prefs::{ApiKeyStore, VoicePreferenceStore, saved_key_error};
use crate::text::{text, text_with};
use base64::Engine as _;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const TRANSCRIPTION_TIMEOUT_MS: f64 = 180_000.0;
const TRANSCRIPTION_TIMEOUT_PER_AUDIO_SECOND_MS: f64 = 1_500.0;
const SPEECH_CHECK_TIMEOUT_MS: f64 = 30_000.0;
const SPEECH_CHECK_TIMEOUT_PER_AUDIO_SECOND_MS: f64 = 100.0;
pub const GROQ_API_ADDRESS: &str = "https://api.groq.com/openai/v1";
pub const WAV_HEADER_BYTES: usize = 44;
pub const BYTES_PER_SECOND: usize = 32_000;

/// The C API library and the speech detector in the voice runtime folder.
pub const SPEECH_DETECTOR: &str = "silero_vad_v5.onnx";

pub fn groq_model(model_id: &str) -> &'static str {
    if model_id == "groq-whisper-large-v3" { "whisper-large-v3" } else { "whisper-large-v3-turbo" }
}

/// `MODEL_ENGINES`.
pub fn model_engine(model_id: &str) -> Engine {
    match model_id {
        "whisper-turbo" => Engine::Whisper,
        "cohere-transcribe-03-2026" => Engine::CohereTranscribe,
        _ => Engine::NemoTransducer,
    }
}

/// `LEADING_SILENCE_SAMPLES`.
fn leading_silence_samples(model_id: &str) -> u64 {
    if model_id == "bark-3.0-plus" { 4_000 } else { 0 }
}

/// `TRANSCRIPTION_SESSION_CONFIGS`.
pub fn session_config(model_id: &str) -> &'static str {
    match model_id {
        "parakeet-tdt-0.6b-v3" | "parakeet-unified-en-0.6b" | "bark-3.0-plus" => "no-arena.cfg",
        _ => "",
    }
}

/// `transcriptionHostThreads(availableParallelism())`.
pub fn transcription_host_threads(processors: usize) -> usize {
    (processors / 2).clamp(4, 6)
}

/// `hostLanguage(modelId, language)`.
pub fn host_language(model_id: &str, language: &str) -> String {
    if model_engine(model_id) == Engine::NemoTransducer {
        return String::new();
    }
    let used = contract::voice_model(model_id).map_or_else(|| language.to_owned(), |model| contract::model_language(model, language));
    if used == contract::AUTOMATIC_VOICE_LANGUAGE { String::new() } else { used }
}

/// `toFixed(1)` of a duration in seconds, for the log.
fn seconds(bytes: usize) -> String {
    crate::js::fixed1(bytes as f64 / BYTES_PER_SECOND as f64)
}

fn timeout_ms(milliseconds: f64) -> Duration {
    Duration::from_secs_f64(milliseconds / 1_000.0)
}

/// The cause of a failed local transcription, for the log and the answer.
enum Cause {
    Ask(AskError),
    Other,
}

impl Cause {
    fn category(&self) -> &'static str {
        match self {
            Cause::Ask(AskError::Failure(failure)) => failure.name(),
            Cause::Ask(AskError::HostExited) => "host-exited",
            Cause::Ask(AskError::TimedOut) => "timeout",
            Cause::Other => "inference-failed",
        }
    }

    /// `userFacingError(error)`.
    fn user_facing(&self) -> VoiceError {
        match self {
            Cause::Ask(AskError::TimedOut) => VoiceError::text("error.voice.transcriptionTimedOut"),
            Cause::Ask(AskError::Failure(Failure::RuntimeUnavailable)) => VoiceError::text("error.voice.prepareRequired"),
            _ => VoiceError::text("error.voice.transcriptionFailed"),
        }
    }
}

pub struct DictationConfig {
    pub library: PathBuf,
    pub speech_detector: PathBuf,
    pub model_directories: BTreeMap<String, PathBuf>,
    pub host_threads: usize,
    pub groq_address: String,
}

pub struct Dictation {
    library: PathBuf,
    speech_detector: PathBuf,
    host_threads: usize,
    pub groq_address: String,
    models: BTreeMap<String, Arc<ModelService>>,
    pub preferences: Arc<VoicePreferenceStore>,
    pub elevenlabs_keys: Arc<ApiKeyStore>,
    pub groq_keys: Arc<ApiKeyStore>,
    host: Arc<HostClient>,
    events: Events,
    busy: AtomicBool,
    queue: tokio::sync::Semaphore,
}

impl Dictation {
    pub fn new(
        config: DictationConfig,
        preferences: Arc<VoicePreferenceStore>,
        elevenlabs_keys: Arc<ApiKeyStore>,
        groq_keys: Arc<ApiKeyStore>,
        host: Arc<HostClient>,
        events: Events,
        rewrite: Option<crate::models::UrlRewrite>,
    ) -> Self {
        let models = contract::LOCAL_VOICE_MODEL_IDS
            .iter()
            .map(|id| {
                let forward = events.clone();
                let listener: crate::models::StatusListener =
                    Arc::new(move |status: &ModelStatus| forward.emit(events::MODEL_STATUS, status.to_json()));
                let directory = config.model_directories.get(*id).cloned().unwrap_or_default();
                ((*id).to_owned(), ModelService::new(id, directory, listener, rewrite.clone()))
            })
            .collect();
        Self {
            library: config.library,
            speech_detector: config.speech_detector,
            host_threads: config.host_threads,
            groq_address: config.groq_address,
            models,
            preferences,
            elevenlabs_keys,
            groq_keys,
            host,
            events,
            busy: AtomicBool::new(false),
            queue: tokio::sync::Semaphore::new(1),
        }
    }

    pub fn model(&self, model_id: &str) -> Option<&Arc<ModelService>> {
        self.models.get(model_id)
    }

    pub fn host(&self) -> &Arc<HostClient> {
        &self.host
    }

    pub async fn get_model_status(&self) -> VoiceResult<ModelStatus> {
        let model_id = self.preferences.get().0.model_id;
        self.status(&model_id).await
    }

    pub async fn hears_recordings(&self) -> VoiceResult<bool> {
        let status = self.get_model_status().await?;
        let takes_recordings = contract::is_local_voice_model_id(&status.model_id) || contract::is_groq_voice_model_id(&status.model_id);
        Ok(status.phase == Phase::Ready && takes_recordings)
    }

    pub async fn get_model_statuses(&self) -> VoiceResult<Vec<ModelStatus>> {
        let mut statuses = Vec::new();
        for model_id in contract::VOICE_MODEL_IDS {
            statuses.push(self.status(model_id).await?);
        }
        Ok(statuses)
    }

    pub async fn prepare_model(&self) -> VoiceResult<ModelStatus> {
        let model_id = self.preferences.get().0.model_id;
        self.download_model(&model_id).await
    }

    pub async fn download_model(&self, model_id: &str) -> VoiceResult<ModelStatus> {
        let Some(model) = self.models.get(model_id) else { return Ok(self.cloud_status(model_id)) };
        match self.runtime_missing(model_id) {
            Some(missing) => Ok(missing),
            None => model.prepare().await,
        }
    }

    pub async fn cancel_model_download(&self, model_id: &str) -> VoiceResult<ModelStatus> {
        let Some(model) = self.models.get(model_id) else { return Ok(self.cloud_status(model_id)) };
        match self.runtime_missing(model_id) {
            Some(missing) => Ok(missing),
            None => model.cancel().await,
        }
    }

    pub async fn remove_model(&self, model_id: &str) -> VoiceResult<ModelStatus> {
        let Some(model) = self.models.get(model_id) else {
            return Err(VoiceError::new("A cloud model has no files to remove."));
        };
        if self.busy.load(Ordering::SeqCst) {
            return Err(VoiceError::text("error.voice.removeBusy"));
        }
        let host = Arc::clone(&self.host);
        let owner = model_id.to_owned();
        let end_host = Box::pin(async move {
            if host.host_model().as_deref() == Some(owner.as_str()) {
                host.end_host().await;
            }
        });
        model.remove(end_host).await
    }

    pub fn get_settings(&self) -> Value {
        self.preferences.state_json()
    }

    pub async fn set_settings(&self, settings: VoiceSettings) -> VoiceResult<Value> {
        self.preferences.set(settings).await
    }

    /// `setApiKey(provider, key)`; `end_stream` ends the Scribe stream when the ElevenLabs key is removed.
    pub async fn set_api_key(&self, provider: &str, key: Option<String>, end_stream: impl FnOnce()) -> VoiceResult<ModelStatus> {
        let removed = key.is_none();
        self.keys(provider).set(key).await.map_err(|failure| saved_key_error(&failure, provider))?;
        if removed && provider == "elevenlabs" {
            end_stream();
        }
        let statuses: Vec<ModelStatus> = contract::VOICE_MODELS
            .iter()
            .filter(|model| matches!(model.kind, contract::ModelKind::Cloud { provider: owner } if owner == provider))
            .map(|model| self.cloud_status(model.id))
            .collect();
        for status in &statuses {
            self.events.emit(events::MODEL_STATUS, status.to_json());
        }
        let in_use = self.preferences.get().0.model_id;
        Ok(statuses
            .iter()
            .find(|status| status.model_id == in_use)
            .or(statuses.first())
            .cloned()
            .unwrap_or_else(|| self.cloud_status(contract::ELEVENLABS_VOICE_MODEL_ID)))
    }

    fn keys(&self, provider: &str) -> &Arc<ApiKeyStore> {
        if provider == "groq" { &self.groq_keys } else { &self.elevenlabs_keys }
    }

    /// `removeRetiredModelFiles()`.
    pub async fn remove_retired_model_files(&self) -> VoiceResult<()> {
        for model_id in contract::LOCAL_VOICE_MODEL_IDS {
            if let Some(model) = self.models.get(model_id) {
                model.remove_retired_files().await?;
            }
        }
        Ok(())
    }

    /// `shutdown()` without the stream: the host and the downloads stop.
    pub async fn shutdown(&self) {
        self.host.shutdown();
        for model in self.models.values() {
            model.shutdown().await;
        }
    }

    async fn status(&self, model_id: &str) -> VoiceResult<ModelStatus> {
        let Some(model) = self.models.get(model_id) else { return Ok(self.cloud_status(model_id)) };
        match self.runtime_missing(model_id) {
            Some(missing) => Ok(missing),
            None => model.get_status().await,
        }
    }

    /// `#cloudStatus(modelId)`.
    pub fn cloud_status(&self, model_id: &str) -> ModelStatus {
        let provider = cloud_provider(model_id);
        if self.keys(provider).get().is_some() {
            ModelStatus::new(model_id, Phase::Ready, None, None)
        } else {
            let message = text_with("error.voice.cloud.keyRequired", &[("provider", contract::provider_name(provider))]);
            ModelStatus::new(model_id, Phase::Missing, None, Some(message))
        }
    }

    /// `#runtimeMissing(modelId)`: the error status (also sent as an event) when the speech engine is not installed.
    fn runtime_missing(&self, model_id: &str) -> Option<ModelStatus> {
        if self.library.exists() {
            return None;
        }
        let status = ModelStatus::new(model_id, Phase::Error, None, Some(text("error.voice.runtimeUnavailable")));
        self.events.emit(events::MODEL_STATUS, status.to_json());
        Some(status)
    }

    /// `transcribe(audio)`: one recording at a time, at Groq or on this computer, by the chosen model. The caller
    /// runs it to the end even when the renderer's call goes away (the TypeScript service forks it in its scope).
    pub async fn transcribe(&self, audio: &[u8]) -> VoiceResult<Value> {
        self.queued(async {
            let (settings, _) = self.preferences.get();
            if contract::is_groq_voice_model_id(&settings.model_id) {
                return self.transcribe_at_groq(audio, &settings.model_id, &settings.language).await;
            }
            self.transcribe_local(audio, &settings.model_id, &settings.language).await
        })
        .await
    }

    /// `#transcribeAtGroq(audio, modelId, language)`: no upload when the recording has no speech.
    async fn transcribe_at_groq(&self, audio: &[u8], model_id: &str, language: &str) -> VoiceResult<Value> {
        let Some(api_key) = self.groq_keys.get().filter(|key| !key.is_empty()) else {
            return Err(VoiceError::text_with(
                "error.voice.cloud.keyRequired",
                &[("provider", contract::provider_name("groq"))],
            ));
        };
        if !self.has_speech(audio.get(WAV_HEADER_BYTES..).unwrap_or_default()).await {
            return Ok(json!({ "text": "" }));
        }
        let started = Instant::now();
        let audio_seconds = seconds(audio.len().saturating_sub(WAV_HEADER_BYTES));
        let target = crate::server::ServerTarget { address: self.groq_address.clone(), api_key: Some(api_key) };
        let caller = crate::server::TranscriptionCaller { label: "Groq", refused: Some(&groq_refusal) };
        let result = crate::server::transcribe_recording(&target, groq_model(model_id), audio, language, &caller).await?;
        let text = result.get("text").and_then(Value::as_str).unwrap_or_default();
        if crate::js::length(text) > contract::MESSAGE_TEXT_LIMIT {
            return Err(VoiceError::new("The voice transcript is too long."));
        }
        tracing::info!("Groq transcription of {audio_seconds}s completed in {}ms.", started.elapsed().as_millis());
        Ok(result)
    }

    /// `transcribe(audio)` with a model on this computer (the caller holds the queue).
    pub async fn transcribe_local(&self, audio: &[u8], model_id: &str, language: &str) -> VoiceResult<Value> {
        if !contract::is_local_voice_model_id(model_id) {
            return Err(VoiceError::text("error.voice.transcriptionFailed"));
        }
        let status = self.download_model(model_id).await?;
        if status.phase != Phase::Ready {
            return Err(VoiceError::new(status.message.unwrap_or_else(|| text("error.voice.modelUnavailable"))));
        }
        let started = Instant::now();
        let pcm = audio.get(WAV_HEADER_BYTES..).unwrap_or_default();
        let audio_seconds = seconds(pcm.len());
        match self.request(pcm, model_id, language).await {
            Ok(text) if crate::js::length(&text) > contract::MESSAGE_TEXT_LIMIT => {
                let cause = Cause::Other;
                tracing::error!(category = cause.category(), "Voice transcription of {audio_seconds}s failed after {}ms.", started.elapsed().as_millis());
                Err(cause.user_facing())
            }
            Ok(text) => {
                tracing::info!("Voice transcription of {audio_seconds}s completed in {}ms.", started.elapsed().as_millis());
                Ok(json!({ "text": text }))
            }
            Err(cause) => {
                tracing::error!(category = cause.category(), "Voice transcription of {audio_seconds}s failed after {}ms.", started.elapsed().as_millis());
                Err(cause.user_facing())
            }
        }
    }

    /// Runs `work` as the TypeScript `transcribe` runs: one at a time, with the busy flag that blocks removals.
    pub async fn queued<T>(&self, work: impl std::future::Future<Output = T>) -> T {
        let _permit = self.queue.acquire().await;
        self.busy.store(true, Ordering::SeqCst);
        let result = work.await;
        self.busy.store(false, Ordering::SeqCst);
        result
    }

    async fn request(&self, pcm: &[u8], model_id: &str, language: &str) -> Result<String, Cause> {
        let directory = self.models.get(model_id).map(|model| model.directory().to_path_buf()).unwrap_or_default();
        let mut question = Map::new();
        question.insert("library".into(), json!(self.library.to_string_lossy()));
        question.insert("modelDirectory".into(), json!(directory.to_string_lossy()));
        question.insert("engine".into(), json!(model_engine(model_id).name()));
        question.insert("language".into(), json!(host_language(model_id, language)));
        question.insert("leadingSilenceSamples".into(), json!(leading_silence_samples(model_id)));
        question.insert("numThreads".into(), json!(self.host_threads));
        question.insert("sessionConfig".into(), json!(session_config(model_id)));
        question.insert("speechDetector".into(), json!(self.speech_detector.to_string_lossy()));
        question.insert("pcm".into(), json!(base64::engine::general_purpose::STANDARD.encode(pcm)));
        let timeout = TRANSCRIPTION_TIMEOUT_MS
            .max(pcm.len() as f64 / BYTES_PER_SECOND as f64 * TRANSCRIPTION_TIMEOUT_PER_AUDIO_SECOND_MS);
        let answer = self.host.ask(question, Some(model_id), timeout_ms(timeout)).await.map_err(Cause::Ask)?;
        match answer.get("text").and_then(Value::as_str) {
            Some(text) => Ok(text.to_owned()),
            None => Err(Cause::Ask(AskError::Failure(Failure::InferenceFailed))),
        }
    }

    /// `#hasSpeech(pcm)`: whether a recording for Groq has speech; true when the check cannot run.
    pub async fn has_speech(&self, pcm: &[u8]) -> bool {
        if !self.library.exists() || !self.speech_detector.exists() {
            return true;
        }
        let mut question = Map::new();
        question.insert("library".into(), json!(self.library.to_string_lossy()));
        question.insert("speechDetector".into(), json!(self.speech_detector.to_string_lossy()));
        question.insert("pcm".into(), json!(base64::engine::general_purpose::STANDARD.encode(pcm)));
        let timeout = SPEECH_CHECK_TIMEOUT_MS
            .max(pcm.len() as f64 / BYTES_PER_SECOND as f64 * SPEECH_CHECK_TIMEOUT_PER_AUDIO_SECOND_MS);
        match self.host.ask(question, None, timeout_ms(timeout)).await {
            Ok(answer) => answer.get("speech").and_then(Value::as_bool).unwrap_or(true),
            Err(error) => {
                let category = Cause::Ask(error).category();
                tracing::warn!(category, "The speech check failed, so the recording is transcribed.");
                true
            }
        }
    }
}

/// `cloudProvider(modelId)`.
pub fn cloud_provider(model_id: &str) -> &'static str {
    contract::VOICE_MODELS
        .iter()
        .find_map(|model| match model.kind {
            contract::ModelKind::Cloud { provider } if model.id == model_id => Some(provider),
            _ => None,
        })
        .unwrap_or("elevenlabs")
}

/// `groqRefusal(status)`.
pub fn groq_refusal(status: u16) -> Option<String> {
    let provider = contract::provider_name("groq");
    match status {
        401 | 403 => Some(text_with("error.voice.cloud.keyRejected", &[("provider", provider)])),
        429 => Some(text_with("error.voice.cloud.rateLimited", &[("provider", provider)])),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_settings_match_the_typescript_service() {
        assert_eq!(transcription_host_threads(1), 4);
        assert_eq!(transcription_host_threads(10), 5);
        assert_eq!(transcription_host_threads(64), 6);
        assert_eq!(host_language("parakeet-tdt-0.6b-v3", "de"), "");
        assert_eq!(host_language("whisper-turbo", "automatic"), "");
        assert_eq!(host_language("whisper-turbo", "de"), "de");
        assert_eq!(session_config("bark-3.0-plus"), "no-arena.cfg");
        assert_eq!(session_config("whisper-turbo"), "");
        assert_eq!(leading_silence_samples("bark-3.0-plus"), 4_000);
        assert_eq!(cloud_provider("groq-whisper-large-v3"), "groq");
        assert_eq!(cloud_provider("elevenlabs-scribe-v2-realtime"), "elevenlabs");
        assert_eq!(groq_model("groq-whisper-large-v3-turbo"), "whisper-large-v3-turbo");
    }
}
