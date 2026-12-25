//! The renderer channels of the group (`voiceIpcHandlers`): each parses its input as voice-inputs.ts does, runs
//! the service and answers.
use crate::Voice;
use crate::error::{VoiceError, VoiceResult};
use crate::inputs;
use crate::models::ModelStatus;
use codebot_bridge::server::{Call, Registry};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;

/// Registers the voice channels.
pub fn register(registry: &mut Registry, voice: &Arc<Voice>) {
    method(registry, voice, "voice:get-model-status", |voice, _| async move {
        status(voice.dictation.get_model_status().await)
    });
    method(registry, voice, "voice:get-model-statuses", |voice, _| async move {
        let statuses = voice.dictation.get_model_statuses().await?;
        Ok(Value::Array(statuses.iter().map(ModelStatus::to_json).collect()))
    });
    method(registry, voice, "voice:prepare-model", |voice, _| async move {
        if voice.server.dictates() {
            let (settings, _) = voice.dictation.preferences.get();
            return Ok(json!({ "modelId": settings.model_id, "phase": "ready", "progress": 100, "message": null }));
        }
        status(detached(async move { voice.dictation.prepare_model().await }).await)
    });
    method(registry, voice, "voice:download-model", |voice, input| async move {
        let model_id = inputs::voice_model_request(&input)?;
        status(detached(async move { voice.dictation.download_model(&model_id).await }).await)
    });
    method(registry, voice, "voice:cancel-model-download", |voice, input| async move {
        let model_id = inputs::voice_model_request(&input)?;
        status(detached(async move { voice.dictation.cancel_model_download(&model_id).await }).await)
    });
    method(registry, voice, "voice:remove-model", |voice, input| async move {
        let model_id = inputs::voice_model_request(&input)?;
        status(detached(async move { voice.dictation.remove_model(&model_id).await }).await)
    });
    method(registry, voice, "voice:get-settings", |voice, _| async move { Ok(voice.dictation.get_settings()) });
    method(registry, voice, "voice:set-settings", |voice, input| async move {
        let settings = inputs::voice_settings(&input)?;
        detached(async move { voice.dictation.set_settings(settings).await }).await
    });
    method(registry, voice, "voice:transcribe", |voice, input| async move {
        let audio = inputs::voice_transcription(&input)?;
        if voice.server.dictates() {
            let (settings, _) = voice.dictation.preferences.get();
            return voice.server.transcribe(audio, &settings.language).await;
        }
        if input.get("onlyReadyModel") == Some(&json!(true)) && !voice.dictation.hears_recordings().await? {
            let key = if voice.on_server { "error.voice.videoModelMissingServer" } else { "error.voice.videoModelMissing" };
            return Err(VoiceError::text(key));
        }
        detached(async move { voice.dictation.transcribe(&audio).await }).await
    });
    method(registry, voice, "voice:set-api-key", |voice, input| async move {
        let (provider, key) = inputs::voice_api_key(&input)?;
        detached(async move {
            let ended = Arc::clone(&voice);
            let status = voice.dictation.set_api_key(&provider, key, move || ended.end_stream()).await?;
            if provider == "elevenlabs" {
                voice.speech.announce_status().await?;
            }
            Ok(status.to_json())
        })
        .await
    });
    method(registry, voice, "voice:start-stream", |voice, _| async move { voice.stream.start().await });
    method(registry, voice, "voice:append-stream", |voice, input| async move { voice.stream.append(&input).await });
    method(registry, voice, "voice:finish-stream", |voice, input| async move { voice.stream.finish(&input).await });
    method(registry, voice, "voice:cancel-stream", |voice, input| async move { voice.stream.cancel(&input) });
    method(registry, voice, "voice:get-speech-settings", |voice, _| async move {
        Ok(voice.speech.get_settings().to_json())
    });
    method(registry, voice, "voice:set-speech-settings", |voice, input| async move {
        let settings = inputs::speech_settings(&input)?;
        detached(async move { Ok(voice.speech.set_settings(settings).await?.to_json()) }).await
    });
    method(registry, voice, "voice:get-speech-model-status", |voice, _| async move {
        status(voice.speech.get_model_status().await)
    });
    method(registry, voice, "voice:set-speech-api-key", |voice, input| async move {
        let (provider, key) = inputs::speech_api_key(&input)?;
        detached(async move {
            if provider == "xai" {
                return status(voice.speech.set_xai_api_key(key).await);
            }
            let ended = Arc::clone(&voice);
            voice.dictation.set_api_key("elevenlabs", key, move || ended.end_stream()).await?;
            status(voice.speech.announce_status().await)
        })
        .await
    });
    method(registry, voice, "voice:download-speech-model", |voice, _| async move {
        status(detached(async move { voice.speech.download_model().await }).await)
    });
    method(registry, voice, "voice:cancel-speech-model-download", |voice, _| async move {
        status(detached(async move { voice.speech.cancel_model_download().await }).await)
    });
    method(registry, voice, "voice:remove-speech-model", |voice, _| async move {
        status(detached(async move { voice.speech.remove_model().await }).await)
    });
    method(registry, voice, "voice:speak", |voice, input| async move {
        let (text, language) = inputs::speech_input(&input)?;
        if voice.server.speaks() {
            return voice.server.speak(&text).await;
        }
        Ok(voice.speech.speak(&voice.cloud_speech, &text, language.as_deref()).await?.to_json())
    });
    method(registry, voice, "voice:warm-speech", |voice, _| async move {
        if !voice.server.speaks() {
            voice.speech.warm().await?;
        }
        Ok(Value::Null)
    });
    method(registry, voice, "voice:keep-recording", |voice, input| async move { voice.live.keep_recording(&input).await });
    method(registry, voice, "voice:get-server", |voice, _| async move { Ok(voice.server.get()) });
    method(registry, voice, "voice:probe-server", |voice, input| async move { voice.server.probe(&input).await });
    method(registry, voice, "voice:set-server", |voice, input| async move { voice.server.set(&input).await });
    method(registry, voice, "voice:start-live", |voice, input| async move { voice.live.start(&input).await });
    method(registry, voice, "voice:stop-live", |voice, input| async move { voice.live.stop(&input).await });
    method(registry, voice, LIVE_RELEASE, |voice, input| async move {
        voice.live.release_owner(owner(&input));
        Ok(Value::Null)
    });
    method(registry, voice, LIVE_DESTROYED, |voice, input| async move {
        voice.live.owner_destroyed(owner(&input));
        Ok(Value::Null)
    });
}

/// Internal: a window (`{ owner }`, its web view label) loaded another page or lost its renderer; its live sessions
/// stop (Electron: `did-start-navigation` of the main frame, `render-process-gone`).
pub const LIVE_RELEASE: &str = "voice:live.release";
/// Internal: a window (`{ owner }`) closed; its live sessions stop (Electron: `destroyed`).
pub const LIVE_DESTROYED: &str = "voice:live.destroyed";

fn owner(input: &Value) -> &str {
    input.get("owner").and_then(Value::as_str).unwrap_or_default()
}

fn status(status: VoiceResult<ModelStatus>) -> VoiceResult<Value> {
    status.map(|status| status.to_json())
}

/// Runs work that the TypeScript service makes uninterruptible (a write, a download step): it finishes even when the
/// call is cancelled.
pub async fn detached<T: Send + 'static>(work: impl Future<Output = VoiceResult<T>> + Send + 'static) -> VoiceResult<T> {
    tokio::spawn(work).await.unwrap_or_else(|error| Err(VoiceError::new(error.to_string())))
}

/// Registers one channel.
pub fn method<F, Fut>(registry: &mut Registry, voice: &Arc<Voice>, name: &'static str, run: F)
where
    F: Fn(Arc<Voice>, Value) -> Fut + Send + Sync + Clone + 'static,
    Fut: Future<Output = VoiceResult<Value>> + Send + 'static,
{
    let voice = Arc::clone(voice);
    registry.register(name, move |call: Call| {
        let voice = Arc::clone(&voice);
        let run = run.clone();
        async move { run(Arc::clone(&voice), call.params).await.map_err(|error| error.rpc()) }
    });
}
