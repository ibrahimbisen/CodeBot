use crate::contract::{self, VoiceServerRoutes};
use crate::error::{VoiceError, VoiceResult};
use crate::live::service_error;
use codebot_app_services::AppServices;
use serde_json::{Value, json};
use std::time::Duration;

pub const CAPABILITY: &str = "voice-server-v1";
pub const STATUS_ROUTE: &str = "/v1/voice-server/status";
pub const TRANSCRIBE_ROUTE: &str = "/v1/voice-server/transcribe";
pub const SPEAK_ROUTE: &str = "/v1/voice-server/speak";
const STATUS_TIMEOUT: Duration = Duration::from_secs(20);
const LINK_TIME: Duration = Duration::from_secs(30);

async fn exchange(
    services: &AppServices,
    server_id: &str,
    path: &str,
    content_type: &'static str,
    body: Vec<u8>,
    timeout: Duration,
) -> VoiceResult<Vec<u8>> {
    let servers = services.servers();
    let online = servers
        .list()
        .await
        .iter()
        .any(|server| server["id"].as_str() == Some(server_id) && server["state"].as_str() == Some("online"));
    if !online {
        return Err(VoiceError::text("error.voice.server.computerOffline"));
    }
    if !servers.supports_capability(server_id, CAPABILITY).await {
        return Err(VoiceError::text("error.voice.server.computerUpdate"));
    }
    let timeout_ms = timeout.as_millis() as u64;
    servers.exchange_bytes(server_id, path, content_type, body, timeout_ms).await.map_err(service_error)
}

fn unreadable() -> VoiceError {
    VoiceError::text("error.voice.server.computerAnswer")
}

fn parsed(answer: &[u8]) -> VoiceResult<Value> {
    serde_json::from_slice(answer).map_err(|_| unreadable())
}

async fn routes(services: &AppServices, server_id: &str) -> VoiceResult<VoiceServerRoutes> {
    let answer = exchange(services, server_id, STATUS_ROUTE, "application/json", b"{}".to_vec(), STATUS_TIMEOUT).await?;
    contract::voice_server_routes(Some(&parsed(&answer)?)).ok_or_else(unreadable)
}

pub async fn models(services: &AppServices, server_id: &str) -> VoiceResult<Value> {
    let routes = routes(services, server_id).await?;
    if !routes.dictation && !routes.speech {
        return Err(VoiceError::text("error.voice.server.computerNotSetUp"));
    }
    Ok(json!({
        "transcription": Vec::from_iter(routes.transcription_model.filter(|_| routes.dictation)),
        "speech": Vec::from_iter(routes.speech_model.filter(|_| routes.speech)),
        "voices": Vec::from_iter(routes.voice.filter(|_| routes.speech)),
    }))
}

pub async fn transcribe(
    services: &AppServices,
    server_id: &str,
    wav: Vec<u8>,
    language: &str,
    timeout: Duration,
) -> VoiceResult<Value> {
    let path = format!("{TRANSCRIBE_ROUTE}?language={language}");
    let answer = exchange(services, server_id, &path, "audio/wav", wav, timeout + LINK_TIME).await?;
    match parsed(&answer)?.get("text") {
        Some(Value::String(text)) => Ok(json!({ "text": crate::js::trim(text) })),
        _ => Err(unreadable()),
    }
}

pub async fn speak(
    services: &AppServices,
    server_id: &str,
    text: &str,
    timeout: Duration,
) -> VoiceResult<(Vec<u8>, u32)> {
    let body = json!({ "text": text }).to_string().into_bytes();
    let answer = exchange(services, server_id, SPEAK_ROUTE, "application/json", body, timeout + LINK_TIME).await?;
    contract::decode_voice_server_wav(&answer).ok_or_else(unreadable)
}
