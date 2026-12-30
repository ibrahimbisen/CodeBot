use std::sync::Arc;

use codebot_team::error::HttpError;
use codebot_team::server::HttpResponse;
use serde_json::Value;

use super::agent_view::require_admin;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;
use crate::texts::text;

pub const CAPABILITY: &str = "voice-server-v1";
const TEXT_LIMIT: usize = 1_000;
const WAV_BYTES_LIMIT: usize = 19_200_044;

pub trait TeamVoiceServer: Send + Sync {
    fn status(&self) -> Value;
    fn transcribe(&self, wav: Vec<u8>, language: String) -> BoxFuture<'_, Result<Value, ServiceFailure>>;
    fn speak(&self, text: String) -> BoxFuture<'_, Result<Vec<u8>, ServiceFailure>>;
}

pub async fn route_voice_server(
    request: &RouteRequest<'_>,
    port: Option<&Arc<dyn TeamVoiceServer>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    let path = request.path;
    if !matches!(path, "/v1/voice-server/status" | "/v1/voice-server/transcribe" | "/v1/voice-server/speak") {
        return Ok(None);
    }
    let Some(port) = port.filter(|_| request.has(CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.voice.server.computerUpdate")));
    };
    require_admin(request)?;
    match path {
        "/v1/voice-server/status" => Ok(Some(RouteAnswer::Json(200, port.status()))),
        "/v1/voice-server/transcribe" => {
            let wav = request
                .raw_body()
                .filter(|wav| wav.len() <= WAV_BYTES_LIMIT)
                .ok_or_else(|| HttpError::new(413, text("error.voice.host.tooLong")))?;
            let language = request.query.iter().find(|(name, _)| name == "language").map(|(_, value)| value.clone());
            let answer = port.transcribe(wav.to_vec(), language.unwrap_or_default()).await;
            Ok(Some(RouteAnswer::Json(200, answer.map_err(ServiceFailure::into_http)?)))
        }
        _ => {
            let body = request.body()?;
            let spoken = body
                .get("text")
                .and_then(Value::as_str)
                .filter(|spoken| !spoken.trim().is_empty() && spoken.encode_utf16().count() <= TEXT_LIMIT)
                .ok_or_else(|| HttpError::new(400, "text is required.".to_string()))?;
            let wav = port.speak(spoken.to_string()).await.map_err(ServiceFailure::into_http)?;
            let headers = vec![
                ("content-type".into(), "audio/wav".into()),
                ("cache-control".into(), "no-store".into()),
                ("x-content-type-options".into(), "nosniff".into()),
            ];
            Ok(Some(RouteAnswer::Raw(HttpResponse { status: 200, headers, body: wav, accept: None })))
        }
    }
}
