//! The voice group of the app (`src/main/ipc/voice-handlers.ts` and the services it composes) for the Tauri app:
//! dictation models and transcription, speech, the Scribe stream, the voice server and live voice. The speech engine
//! is the sherpa-onnx C API in a child process (see [`host`]).
pub mod bytes;
pub mod cloud_speech;
pub mod contract;
pub mod dictation;
pub mod error;
pub mod events;
pub mod host;
pub mod hostproc;
pub mod http;
pub mod inputs;
pub mod joined;
pub mod js;
pub mod live;
pub mod models;
pub mod prefs;
pub mod rpc;
pub mod server;
pub mod speech;
pub mod stream;
pub mod text;

use crate::dictation::{Dictation, DictationConfig};
use crate::error::VoiceResult;
use crate::events::Events;
use crate::host::HostKind;
use crate::hostproc::{HostClient, HostCommand};
use crate::prefs::{ApiKeyStore, SharedCipher, SpeechPreferenceStore, VoicePreferenceStore, VoiceServerPreferenceStore};
use crate::speech::Speech;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

pub use crate::rpc::register;

/// The renderer requests of the group (the `voice` rows of the IPC contract).
pub const RENDERER_METHODS: [&str; 29] = [
    "voice:get-model-status",
    "voice:get-model-statuses",
    "voice:prepare-model",
    "voice:download-model",
    "voice:cancel-model-download",
    "voice:remove-model",
    "voice:get-settings",
    "voice:set-settings",
    "voice:transcribe",
    "voice:set-api-key",
    "voice:start-stream",
    "voice:append-stream",
    "voice:finish-stream",
    "voice:cancel-stream",
    "voice:get-speech-settings",
    "voice:set-speech-settings",
    "voice:get-speech-model-status",
    "voice:set-speech-api-key",
    "voice:download-speech-model",
    "voice:cancel-speech-model-download",
    "voice:remove-speech-model",
    "voice:speak",
    "voice:warm-speech",
    "voice:keep-recording",
    "voice:get-server",
    "voice:probe-server",
    "voice:set-server",
    "voice:start-live",
    "voice:stop-live",
];

/// The renderer events of the group.
pub const RENDERER_EVENTS: [&str; 5] = [
    events::MODEL_STATUS,
    events::STREAM_TRANSCRIPT,
    events::SPEECH_MODEL_STATUS,
    events::SERVER_SETTINGS,
    events::LIVE_EVENT,
];

pub struct VoiceConfig {
    /// The app data folder (Electron's `userData`).
    pub user_data: PathBuf,
    /// The voice resource folder: `<resources>/voice` in the packaged app, `.codebot-build/voice` in development.
    pub resources: PathBuf,
    /// The packaged app keeps downloaded models in `<userData>/runtimes`; development uses the resource folder.
    pub packaged: bool,
    pub cipher: SharedCipher,
    pub services: codebot_app_services::AppServices,
    /// `app.getLocale()`; the process locale when `None`.
    pub system_locale: Option<String>,
    /// How hosts start; the app's own executable when `None`.
    pub host_command: Option<HostCommand>,
    /// The Groq API (tests point it at a local server).
    pub groq_address: Option<String>,
    /// Changes the address of each model file (tests download from a local server).
    pub model_downloads: Option<models::UrlRewrite>,
    /// Sends an event to the app windows (Electron's `sendToRenderer` to `appWindows()`); events are dropped when
    /// `None`.
    pub emit: Option<events::Emit>,
    /// The Scribe address (tests point it at a local server).
    pub scribe: Option<stream::Endpoints>,
    /// The cloud speech addresses (tests point them at a local server).
    pub cloud_speech: Option<cloud_speech::Endpoints>,
    /// The app's log redaction (`registerSecretValue`): the saved API keys (`VoiceApiKeyStore`) and a voice server
    /// key that the user types.
    pub secrets: Option<server::SecretSink>,
    pub on_server: bool,
}

pub struct Voice {
    pub events: Events,
    pub dictation: Arc<Dictation>,
    pub stream: Arc<stream::StreamService>,
    pub speech: Arc<Speech>,
    pub cloud_speech: cloud_speech::Endpoints,
    pub server: Arc<server::VoiceServerService>,
    pub live: Arc<live::LiveVoice>,
    pub services: codebot_app_services::AppServices,
    pub on_server: bool,
}

impl Voice {
    /// The stores load now, as the Electron main process loads them before the window opens; a store that cannot
    /// be read fails the start. Call inside a tokio runtime: the old model files are removed in the background.
    pub fn new(config: VoiceConfig) -> VoiceResult<Arc<Self>> {
        let user_data = config.user_data.clone();
        let locale = config.system_locale.clone().unwrap_or_else(prefs::system_locale);
        let language_folder = user_data.clone();
        let defaults: prefs::LocaleSource = Arc::new(move || {
            let chosen = prefs::app_language(&language_folder);
            if chosen == "system" { locale.clone() } else { chosen }
        });
        let voice_preferences = Arc::new(VoicePreferenceStore::new(user_data.join("voice-preference.json"), defaults));
        voice_preferences.load()?;
        let events = config.emit.clone().map_or_else(Events::new, Events::to);
        let key_store = |name: &str| -> VoiceResult<Arc<ApiKeyStore>> {
            let mut store = ApiKeyStore::new(user_data.join(name), Arc::clone(&config.cipher));
            if let Some(secrets) = config.secrets.clone() {
                store = store.with_secret_sink(secrets);
            }
            let store = Arc::new(store);
            store.load()?;
            Ok(store)
        };
        let elevenlabs_keys = key_store("voice-api-key.json")?;
        let groq_keys = key_store("groq-api-key.json")?;
        let stream = Arc::new(stream::StreamService::new(
            Arc::clone(&elevenlabs_keys),
            Arc::clone(&voice_preferences),
            events.clone(),
            config.scribe.clone().unwrap_or_default(),
        ));
        let runtime = config.resources.join("runtime");
        let library = runtime.join(host::sherpa::library_name());
        let model_directory = |model_id: &str| -> PathBuf {
            let directory = &contract::model_files(model_id).directory;
            if config.packaged {
                user_data.join("runtimes").join(directory)
            } else if model_id == contract::DEFAULT_VOICE_MODEL_ID {
                config.resources.join("model")
            } else {
                config.resources.join(directory)
            }
        };
        let model_directories: BTreeMap<String, PathBuf> =
            contract::LOCAL_VOICE_MODEL_IDS.iter().map(|id| ((*id).to_owned(), model_directory(id))).collect();
        let command = config.host_command.clone().unwrap_or_else(HostCommand::current_exe);
        let processors = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let dictation = Arc::new(Dictation::new(
            DictationConfig {
                library: library.clone(),
                speech_detector: runtime.join(dictation::SPEECH_DETECTOR),
                model_directories,
                host_threads: dictation::transcription_host_threads(processors),
                groq_address: config.groq_address.clone().unwrap_or_else(|| dictation::GROQ_API_ADDRESS.to_owned()),
            },
            voice_preferences,
            Arc::clone(&elevenlabs_keys),
            groq_keys,
            Arc::new(HostClient::new(HostKind::Transcription, command.clone())),
            events.clone(),
            config.model_downloads.clone(),
        ));
        if config.packaged {
            let legacy = user_data.join("runtimes").join("whisper");
            tokio::task::spawn_blocking(move || {
                if let Err(error) = models::remove_legacy_whisper_cache(&legacy) {
                    tracing::warn!(error = %error.message, "Could not remove the old Whisper model cache.");
                }
            });
        }
        let retired = Arc::clone(&dictation);
        tokio::spawn(async move {
            if let Err(error) = retired.remove_retired_model_files().await {
                tracing::warn!(error = %error.message, "Could not remove the old voice model files.");
            }
        });
        let speech_preferences = Arc::new(SpeechPreferenceStore::new(user_data.join("speech-preference.json")));
        speech_preferences.load()?;
        let xai_keys = key_store("xai-api-key.json")?;
        let live = Arc::new(live::LiveVoice::new(
            config.services.clone(),
            Arc::clone(&speech_preferences),
            events.clone(),
        ));
        let speech = Arc::new(Speech::new(
            library,
            model_directory(contract::SPEECH_MODEL_ID),
            speech_preferences,
            elevenlabs_keys,
            xai_keys,
            Arc::new(HostClient::new(HostKind::Speech, command)),
            events.clone(),
            config.model_downloads.clone(),
        ));
        let server_preferences = Arc::new(VoiceServerPreferenceStore::new(user_data.join("voice-server.json")));
        server_preferences.load()?;
        let server_keys = key_store("voice-server-key.json")?;
        let mut server = server::VoiceServerService::new(server_preferences, server_keys, events.clone())
            .with_services(config.services.clone());
        if let Some(secrets) = config.secrets.clone() {
            server = server.with_secret_sink(secrets);
        }
        Ok(Arc::new(Self {
            events,
            dictation,
            stream,
            speech,
            cloud_speech: config.cloud_speech.clone().unwrap_or_default(),
            server: Arc::new(server),
            live,
            services: config.services,
            on_server: config.on_server,
        }))
    }

    /// Ends the Scribe stream (`#endStream()`).
    pub fn end_stream(&self) {
        self.stream.end();
    }

    /// The Electron quit: the windows close (their live sessions stop), then the transcription service (order 70:
    /// the stream, the host, the model downloads), then speech (71).
    pub async fn stop(&self) {
        self.live.stop_all().await;
        self.stream.end();
        self.dictation.shutdown().await;
        self.speech.shutdown().await;
    }
}
