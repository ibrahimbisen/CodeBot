//! `voice` (`IPC_ENDPOINTS.voice`), owner VOICE. Electron: `src/main/ipc/voice-handlers.ts`, with the services of
//! `crates/voice` (`codebot_voice`): dictation models and transcription, the Scribe stream, speech, the voice server.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group, SECRET_STORAGE_UNAVAILABLE};
use codebot_bridge::server::Registry;
use codebot_voice::{Voice, VoiceConfig};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

pub const GROUP: Group = Group {
    name: "voice",
    requests: &[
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
    ],
    remote: &["voice:start-live"],
    events: &[
        "voice:model-status",
        "voice:stream-transcript",
        "voice:speech-model-status",
        "voice:server-settings",
        "voice:live-event",
    ],
    register,
};

/// The windows close before the teardown of the Electron app; their live voice sessions stop then.
const LIVE_TEARDOWN_ORDER: f64 = 0.0;
/// `TEARDOWN_ORDER.voice` and `.speech` of `src/main/application-services.ts`.
const VOICE_TEARDOWN_ORDER: f64 = 70.0;
const SPEECH_TEARDOWN_ORDER: f64 = 71.0;

/// The voice resource folder: `<resources>/voice` (Electron's `process.resourcesPath/voice`, or
/// `.codebot-build/voice` in development); `.codebot-build/voice` of the repository when the host did not say (tests,
/// the sidecar).
fn voice_resources(context: &Context) -> PathBuf {
    match &context.resources {
        Some(resources) => resources.join("voice"),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.codebot-build/voice"),
    }
}

#[derive(Default)]
pub struct StartedVoice(OnceLock<Arc<Voice>>);

impl StartedVoice {
    pub fn get(&self) -> Option<Arc<Voice>> {
        self.0.get().cloned()
    }
}

pub fn started(context: &Context) -> Arc<StartedVoice> {
    context.shared(|_| StartedVoice::default())
}

fn register(registry: &mut Registry, context: &Context) {
    let windows = context.clone();
    let statuses = super::host_admin::voice_model_statuses(context);
    let config = VoiceConfig {
        user_data: context.user_data.clone(),
        resources: voice_resources(context),
        packaged: context.packaged,
        cipher: Arc::new(context.cipher(SECRET_STORAGE_UNAVAILABLE)),
        services: context.services.clone(),
        system_locale: None,
        host_command: None,
        groq_address: None,
        model_downloads: None,
        emit: Some(Arc::new(move |event: &str, payload: Value| {
            statuses.saw(event, &payload);
            windows.emit(event, payload);
        })),
        scribe: None,
        cloud_speech: None,
        // `registerSecretValue` of `VoiceApiKeyStore` and `VoiceServerService`: the log redaction of the process.
        secrets: Some(Arc::new(|value: &str| codebot_runtime::redaction::register_secret_value(value, false))),
        on_server: context.local_server_child.is_some(),
    };
    // Electron loads these stores before the window opens and does not start when one cannot be read.
    let voice = match Voice::new(config) {
        Ok(voice) => voice,
        Err(error) => {
            tracing::error!(error = %error.message, "The voice services could not start.");
            return;
        }
    };
    codebot_voice::register(registry, &voice);
    super::host_admin::install_voice(context, &voice);
    let _ = started(context).0.set(Arc::clone(&voice));
    let live = Arc::clone(&voice);
    context.on_shutdown(LIVE_TEARDOWN_ORDER, "live voice", move || async move { live.live.stop_all().await });
    let transcription = Arc::clone(&voice);
    context.on_shutdown(VOICE_TEARDOWN_ORDER, "voice transcription", move || async move {
        transcription.stream.end();
        transcription.dictation.shutdown().await;
    });
    context.on_shutdown(SPEECH_TEARDOWN_ORDER, "speech", move || async move { voice.speech.shutdown().await });
}
